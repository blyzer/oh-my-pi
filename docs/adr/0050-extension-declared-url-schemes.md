# 0050. Extension-declared URL schemes

Status: accepted by the owner on 2026-11-11, with conditions (see Decision record 2026-11-11); write contract added by the amendment of 2026-12-02; implementation status: Implemented (see the amendment of 2026-12-16)
Date: 2026-11-10
Area: tools

## Context

[ADR 0027](0027-read-materializes-resources.md) makes `Read` the one materializer for resources, and [ADR 0049](0049-tiered-integration-architecture.md) D2.5 keeps `pr://` and `issue://` forge-neutral. The 2026-11-09 text of both records said the scheme vocabulary does not grow, and that an extension which needs a readable resource uses `mcp://` or a device. That overstates the code. This change softens those sentences to the built-in vocabulary and points the extension path here.

The built-in vocabulary is closed. Schemes an RPC host declares are already readable, through one unknown-scheme fallback, with line selection in core. An installed extension cannot declare a scheme today. This record is the missing declaration path. It does not add a built-in scheme, and it does not add a second resolver.

Prior product behavior being recovered: a read of a resource URI outside the built-in schemes could be served from a mounted MCP server. The omp1 sources for that fallback are not in this repository. This record cites no path or line for them.

### Evidence

Citations in the table are paths on this docs tip, `omp2` at `580d3fb9fb`. The same facts were re-checked at `bf39a439a0` (phase4-scheme, the envd-03 tip after #557). Where that tip moved a symbol, the later location is in the last column. Those split paths are not on this docs tip.

| Fact | This docs tip (`580d3fb9fb`) | At `bf39a439a0` |
|---|---|---|
| Built-in `Scheme` is a closed enum. `Http` accepts the `https` alias. `Unknown` is the variant for a syntactically valid name outside the vocabulary. `ALL` is the dense built-in list. `parse` maps an unrecognized name to `Unknown` | `crates/tools/src/read/resolver.rs:181-222` (`https` at 185-186, `Unknown` at 222); `ALL` at 227; `parse` at 231-232. Frozen copy: `crates/tools/url-vocab.json`, packed by `crates/py/build.rs` | Same lines |
| `install_unknown_fallback` installs one raw-scheme fallback and does not register `Scheme::Unknown` in the dense table | `crates/tools/src/read/resolver.rs:608-612` | Same lines |
| Production installs `HostUriResolver` as that fallback | `crates/envd/src/tool_url.rs:532-534` | `crates/envd/src/tool_url.rs:545-546` |
| `HostUriResolver` is documented as the resolver for schemes declared by the RPC host. Its read calls `resolve_read`, then `select_bytes` | `crates/envd/src/tool_url/host.rs:40-44` and 78-84 | Same lines |
| `HostResources::resolve_read` is the host broker | `crates/envd/src/tools.rs:3483` | `crates/envd/src/tools/bridges.rs:426-428` |
| `select_bytes` applies a line selector in core and returns the body unchanged for any other selector | `crates/envd/src/tool_url.rs:877-885` | `crates/envd/src/tool_url.rs:890-895` |
| A control read of `Scheme::Unknown` dispatches `read_unknown` | `crates/envd/src/server.rs:1494-1495` | `crates/envd/src/server/control_factories.rs:433-434` |
| An RPC host declares schemes from Python with `HostUri`. The bridge replaces one generation through `set_host_uri_schemes`. Names match `^[a-z][a-z0-9+.-]*$`, are unique after normalization, and a generation holds at most 32 | `crates/py/python/omp_rpc/host_uris.py:53-62`; `crates/rpc/src/client.rs:1387-1434`; `crates/rpc/src/protocol.rs:477` | `HostUri` at the same lines |
| Chat `/reload-plugins` posts `Mutation::ReloadExtensions`. `ExtensionReloadHandle::reload` drains idle extension hosts and starts the next generation. `quarantine_extensions` stops revoked hosts and keeps their static routes | `crates/chat/src/commands/tools.rs:543-547`; `crates/envd/src/lib.rs:677-681`; `crates/envd/src/server.rs:3405-3408` | Reload handle at `crates/envd/src/lib.rs:698-706`; quarantine at `crates/envd/src/server/session.rs:1102-1105` |
| Extensions cannot declare schemes. The deployment manifest has no `schemes` field. `omp.urls.schemes` returns the frozen built-in table | `crates/ext/src/config.rs:1356-1372`; `crates/py/python/omp/urls.py:114-124` | Same gap |

`Scheme::accepts_selectors` is false for `Mcp` and `Unknown` (`resolver.rs:236-238`). `parse_uri("custom://pending:raw")` therefore keeps `pending:raw` in the resource (`crates/tools/src/read/selector.rs:679-680` and the test at 887-889). `select_bytes` still runs for a host read, and it applies a range only when the parsed selector is already `Lines`. A declared scheme does not receive the shared line grammar until this record says it does.

## Decision

### D1. One canonical spelling; no aliases in v1

A declared scheme has one canonical spelling. The spelling matches the host-URI grammar already enforced by `set_host_uri_schemes`: `^[a-z][a-z0-9+.-]*$`, normalized to lowercase, at most `MAX_HOST_URI_SCHEME_BYTES`.

The only built-in alias pair is `http` / `https` (`Scheme::Http`). A declared spelling that collides with any built-in wire name in `url-vocab.json`, including `https`, is refused.

**Owner decision, 2026-11-11.** A declaration carries one spelling; v1 has no aliases. A declared spelling that collides with any built-in wire name in `url-vocab.json` is refused. The built-in wire names are `file`, `http`, `https`, `artifact`, `history`, `agent`, `local`, `memory`, `mcp`, `skill`, `rule`, `omp`, `issue`, `pr`, `ssh`, `security`, `vault`, `job`, `attachment` and `conflict` (`crates/tools/url-vocab.json`, the source of truth). An alias would be a second prompt surface and a second key in the frozen alias map (`omp/urls.py` `_SCHEME_ALIASES`); a later record may add aliases.

### D2. The built-in vocabulary does not grow

`Scheme`, `Scheme::ALL`, and `crates/tools/url-vocab.json` stay the closed built-in vocabulary. `Scheme::parse` keeps mapping every other syntactically valid name to `Unknown`.

No vendor concept adds a built-in scheme. A GitLab merge request stays `pr://…`, as [ADR 0049](0049-tiered-integration-architecture.md) D2.5 already requires. `gitlab://` and `mr://` are not built-ins. An extension may document its own resources under a scheme it declares; it may document a merge request as `pr://…`.

### D3. Declared schemes are served by the existing unknown-scheme fallback

Production keeps one fallback: `install_unknown_fallback` → `HostUriResolver`. A read of `Scheme::Unknown` keeps dispatching `read_unknown`. The handler result keeps passing through `select_bytes` in core.

An extension does not call `ResolverTableBuilder::register`, does not add a `Scheme` variant, and does not install a second fallback. `register` already rejects `Scheme::Unknown`.

The extension-facing registration is additive. The host bridge underneath stays the generation replace that `set_host_uri_schemes` already performs (`client.rs:1387-1388`). The environment publishes one generation that is the union of the RPC host's schemes and every live extension's schemes. One extension's registration does not erase another's.

### D4. Manifest field `schemes` and additive `omp.schemes`

An installed extension declares its schemes in the manifest field `schemes`. Each entry names the canonical spelling, a short description, whether the resource is immutable, and whether it is writable. Effects (fetch hosts, credentials) ride the manifest's existing capability declaration ([ADR 0049](0049-tiered-integration-architecture.md) D4).

At activation the extension registers those schemes through `omp.schemes`, an additive function on the frozen Python surface. Registration accepts a scheme only when the loaded manifest claimed it. A claim the manifest omitted is refused. The API adds a symbol; it does not break the ABI ([ADR 0036](0036-python-for-extensions.md)).

`omp.urls.schemes` continues to return the built-in table. Declared schemes are a separate listing, so the frozen `Scheme` enum stays closed.

### D5. Core owns selectors, the byte ceiling, and effect judgment

For a scheme this extension declared, core splits the shared line-selector grammar before dispatch and applies it with `select_bytes` after the handler returns the body. The handler sees the resource without that selector.

`mcp://` stays selector-opaque. An undeclared `Unknown` URI stays selector-opaque too: a trailing `:12` or `:raw` remains part of the resource, which is what `parse_uri` does today.

The byte ceiling is the central read bound ([ADR 0009](0009-bound-output-once.md)). An extension does not truncate the model-facing body itself.

Fetch and credential judgment uses the declaration. A declared scheme with no fetch and no credentials is a local read. Anything the declaration omits stays `Effects::unknown()`, which is the exec approval tier.

**Current behavior, verified 2026-11-11, differs from the paragraph above.** A read of a raw foreign scheme reaches `read_unknown_fetch` (`crates/tools/src/read.rs:971`, `crates/tools/src/read/resolver.rs:767`), which returns the installed fallback's `read_fetch`. The envd fallback is `UrlResolver::Host`, and `crates/envd/src/tool_url.rs:453` answers `Some(FetchEffects { credentials: false })` for every host URI: an approval-tier `Fetch` (anonymous network egress, above Read and below Write; `ApprovalTier::from_effects`, `crates/contract/src/posture.rs:365-405`), whatever the extension declared. It is neither `Effects::unknown()` nor a declaration-based judgment. **Condition:** replacing that blanket answer with the declaration-based judgment above is a prerequisite of S3, with a regression test that a declared scheme whose declaration omits fetch and credentials is judged `Effects::unknown()` and that an undeclared foreign scheme never receives a declared scheme's judgment. `read_fetch` returns `Option<FetchEffects>` and cannot express `Effects::unknown()`, which is produced at `crates/agent/src/dispatch.rs:2196`, so S3 must carry the declaration's judgment through a path that can express it; the stale doc comment at `crates/envd/src/tool_url.rs:440-443` ("the environment fetches nothing for it") is corrected in the same slice.

### D6. Lifetime is the extension generation

A declared scheme is live only while the extension generation that registered it is live.

`/reload-plugins` posts `Mutation::ReloadExtensions`. `ExtensionReloadHandle::reload` starts the next generation, and that generation re-registers the extension's manifest schemes. `quarantine_extensions` drops the quarantined extension's schemes and keeps static routes, including every built-in resolver and any scheme still owned by a live extension or the RPC host.

Two extensions claiming one spelling: the first claim stands, and the later claim is refused. The refusal names both extensions. A quarantined scheme does not fall through to another extension.

### D7. Native MCP resource URIs stay with the MCP manager

Mounted MCP resources stay readable as `mcp://`, via `omp.mcp.mount`, as ADR 0027 says. That path is unchanged.

**Owner decision, 2026-11-11.** Native MCP resource URIs stay an MCP-manager concern. An extension that wants them readable tells the model to use `mcp://…`. An extension does not declare a server's native scheme in v1: a native scheme would be a second grammar beside `mcp://`, and a declared native spelling could occupy a name the built-in vocabulary may later need.

### Completion

This record is complete when S1–S5 have landed. It was accepted by the owner on 2026-11-11 with the conditions in the Decision record; D1 and D7 are recorded. The amendment of 2026-12-02 adds one more slice, WC1, outside Phase 2S; it does not reopen S1–S5.

### Non-goals

- No new built-in scheme, and no new `Scheme` variant, for a vendor concept or for an extension.
- No second resolver table and no second unknown-scheme fallback.
- No runtime mutation of the latched wire roster or of tool schemas ([ADR 0024](0024-small-permanent-roster.md)).
- No JavaScript or TypeScript plugin runtime ([ADR 0036](0036-python-for-extensions.md)).
- No extension-held raw provider tokens ([ADR 0049](0049-tiered-integration-architecture.md) D4).
- Declaring a scheme does not replace `pr://`, `issue://`, or `mcp://`.

### Phase placement

ADR 0049 Phase **2S**: after Phase 2 (locality, the table-driven roster) and before Phase 3 (capability features). Phase 2S does not satisfy a Phase 2 or Phase 3 exit criterion, and it does not wait on Phase 4's forge-neutral `pr://` / `issue://` work.

One PR per slice. Each slice lands under the owner acceptance of 2026-11-11 and its conditions.

| Slice | PR | Exit |
|---|---|---|
| S1 | Manifest field `schemes` and additive `omp.schemes`. The manifest parser (`crates/ext`, which has no dependency on the vocabulary) refuses an unclaimed name and a grammar miss; a built-in wire name is refused where the vocabulary is available, in `crates/py`, which packs `crates/tools/url-vocab.json` (`crates/py/build.rs:133`) | A fixture manifest round-trips; `https` and `pr` are refused; `omp.urls.schemes` is unchanged |
| S2 | Fold live claims into one `set_host_uri_schemes` generation served by `HostUriResolver`. Gate `omp.schemes.register` on the loaded manifest's claims, and refuse built-in wire names where claims are folded into the generation: S1 leaves the two unlinked, and `crates/ext` cannot refuse a built-in name | `read` of a declared scheme returns the handler body; a second extension's claim on the same spelling is refused; built-in `pr://` still resolves; the named test `declared_scheme_fold_refuses_builtin_and_unclaimed` shows that a manifest claiming `https` or `pr` is refused at the fold and that registering a name the manifest did not claim is refused |
| S3 | Core line-selector split for declared schemes only, plus effect judgment on the declaration | `widget://id:2-3` returns those lines from core; `custom://pending:raw` for an undeclared scheme still keeps `pending:raw`; `mcp://` stays opaque |
| S4 | Rebind on `ExtensionReloadHandle::reload`; drop on `quarantine_extensions` | After `/reload-plugins` the scheme still reads; after quarantine it does not, and a built-in route still reads |
| S5 | Model-facing listing of declared schemes, without a roster or schema change, plus the joined conformance test | The conformance test covers install, read, selector, reload, quarantine, and a stable built-in route |

D1 and D7 are recorded (2026-11-11). S1 may start. S2 starts after S1 lands. S3 depends on S2 and on the D5 prerequisite above. S4 depends on S2. S5 depends on S3 and S4.

### Acceptance tests

- A built-in spelling, including the `https` alias, is refused at declaration.
- A declared scheme is readable through `read` and through `omp.urls.read` of an `Unknown` scheme, and the body passes through `select_bytes`.
- A declared scheme's line selector is applied in core. An undeclared unknown URI and `mcp://` keep their current opaque grammar.
- Reload re-registers the scheme. Quarantine removes it and leaves static routes in place.
- Two extensions cannot own one spelling. One extension's registration cannot erase another's.
- The latched tool roster and the `Scheme` enum are unchanged by installing the fixture extension.
- With D7, a server-native MCP URI is not a declared scheme. `mcp://` still reads the mounted resource.

## Alternatives considered

| Alternative | Why not |
|---|---|
| Grow `Scheme` and `url-vocab.json` for each extension | Reopens the closed built-in vocabulary, edits the frozen Python enum, and invalidates the prompt prefix that ADR 0024 latches |
| Vendor-specific built-in schemes (`mr://`, `gitlab://`) and vendor tools (`gitlab@1`) | The rejection in ADR 0049 stands. An adapter documents merge requests as `pr://…` |
| Leave extensions on `mcp://` and devices only | That remains available. It does not recover a scheme the extension owns and the model can `read` directly; the RPC host can already do that through `HostUri` |
| A second resolver table beside `HostUriResolver` | The production table already has one unknown-scheme fallback. A second table splits selector, effect, and byte-ceiling behavior |
| Extension-local reader tools | ADR 0027 prohibits a roster sibling for a format `Read` already projects |

## Consequences

**Easier:**

- An installed extension documents `widget://<id>` and `Read` materializes it, with line selection and the central byte ceiling.
- Adding that scheme edits no `Scheme` variant and no `url-vocab.json` row.
- Forge adapters keep documenting merge requests as `pr://…`.

**Prohibited:** a new built-in scheme for a vendor concept or an extension; registering a built-in wire name; a second unknown-scheme fallback; an extension replacing another extension's generation; raw provider tokens in the extension.

**Costs accepted:**

- A manifest field and one additive Python symbol, `omp.schemes`.
- A generation-scoped union published through `set_host_uri_schemes`.
- A line-selector split that applies to declared schemes and leaves undeclared `Unknown` URIs and `mcp://` opaque.
- Two owner decisions (D1 aliases, D7 native MCP URIs) recorded 2026-11-11, before S2.

## Decision record 2026-11-11

The owner accepted this record on 2026-11-11, on the recommendation of a three-lens council (requirements, risk, simplicity), with these conditions:

1. **D1:** one canonical spelling, no aliases in v1; built-in wire names are refused.
2. **D7:** extensions use `mcp://`; no declared native MCP URI schemes.
3. **D5 correction:** the record said an unreported foreign scheme stays `Effects::unknown()`. The code answers `FetchEffects { credentials: false }` for every host URI (`crates/envd/src/tool_url.rs:453`). Replacing that with the declaration-based judgment is a prerequisite of S3, with the regression test named in D5.
4. **S1 placement:** the built-in-name refusal belongs in `crates/py`, which packs the vocabulary; `crates/ext` has no dependency on it.

The five-slice plan is unchanged. One council reviewer argued that S2 and S4 could merge and that S3 and the S5 listing could be deferred; that is recorded as an option for the owner, not adopted. S2 to S5 stay gated as the sequencing above says.

**Unchanged:** the `Scheme` enum, `url-vocab.json`, the latched wire roster, journal schema, and `mcp://` via `omp.mcp.mount`.

## Amendment (2026-12-02): the write contract for declared schemes

The owner accepted this amendment on 2026-12-02 as open question O1 of [ADR 0058](0058-context-url-schemes.md), with that record's recommendation. The text below is the normative form of 0058 D1a.

**Why.** D4 names a `writable` flag, but no decision here says what a write to a declared scheme does, and D5 and the S2 to S5 exits cover reads only. Today `SchemeGeneration::resolve_write` (`crates/envd/src/tool_url/scheme_generation.rs:360`) refuses every write with `declared scheme writes are not enabled` (`WRITE_NOT_ENABLED`, line 33), and no write byte bound exists. A first-party extension that wants to accept a write needs a contract that core, not the extension, enforces.

**What does not change.** D1 to D7 stand. D4 stays as written: `writable` is the admission bit, and `max_write_bytes` below is an added bound, not a replacement. Which scheme uses the contract, how it is enabled and disabled, and what it does with the body belong to the extension and to 0058 (`out://`, its `out.enabled` convar, its 64 KiB declaration). They are not decided here.

**Contract.**

- **Admission.** A write is accepted for a scheme only when its manifest entry sets `writable` (D4) and the scheme is live in the current generation (D6). A write to a scheme that is not writable, or not live, is refused. The `Scheme` enum, `url-vocab.json`, the latched roster, and `omp.urls.schemes` are unchanged.
- **Bound.** The manifest entry may carry `max_write_bytes`, a byte count of the body. Core enforces it. A hard core ceiling of 64 KiB applies when the field is absent or larger, so the effective bound is the smaller of the field and 64 KiB. A body over the effective bound is refused before dispatch. The bound is applied once, in core, not trusted to the extension ([ADR 0009](0009-bound-output-once.md)). The field is added to `SchemeDeclaration` (`crates/ext/src/scheme.rs:176`, which refuses unknown fields), and has to reach `SchemeClaim` and `LiveScheme` (`crates/envd/src/tool_url/scheme_generation.rs`), the FREEZE snapshot row (`crates/envd/src/worker.rs`), and the Python `Declaration` (`crates/py/python/omp/schemes.py`), as `writable` does today.
- **Dispatch.** A write to a declared scheme goes through the `write` tool: `route_resource_mutation` (`crates/tools/src/read/mutation.rs:84`) maps an unknown scheme to `MutationCapability::Host`; `DocumentHost::write_resource` (`crates/envd/src/tool_document.rs:1688`) calls `host::write` (`crates/envd/src/tool_url/host.rs:154`); that calls `HostResources::resolve_write` on the broker, which is the `SchemeGeneration`. The contract is that it reaches the owning extension's handler through that generation, as a read reaches its handler through CONTROL `omp.schemes.read`. The write is whole-body only: a partial selector is refused (`MutationRouteFault::PartialSelector`). The registration shape of the handler and the CONTROL callback name are fixed by WC1, not here.
- **Caller gate.** Superseded by the amendment "Amendment (2026-12-02, second): the subagent gate is per declaration" below. The global rule that stood here no longer applies: the gate is per declared scheme, and the depth comes from the connection, not from a convar.
- **Effect classes.** Approval comes from the declaration, as D5 does for reads. A declaration with no fetch and no credentials is effect-free and gets the read tier (owner decision O2 in 0058). A declaration with fetch or credentials gets the judgment D5 already gives it. For a write, a target the declaration does not narrow (undeclared, unwritable, or fetching) keeps the write tool's declared maximum, `documents.write_globs = ["**"]` (`spec()` in `crates/tools/src/write.rs`), which is the write tier, not `Effects::unknown()` (`crates/tool/src/lib.rs:621`, the exec tier). Amendment (2026-12-13) states the judgment and its pin.
- **Refusal.** The refusals above all happen before the handler is called: not writable, not live, over the bound, and the caller gate. They surface as write faults (`write_rejected`, `crates/envd/src/tool_document.rs:2427`). The exact texts are not fixed here, except that `declared scheme writes are not enabled` stays in force until WC1 lands.
- **Lifecycle.** Liveness is D6: a reload re-registers the scheme, and quarantine drops it, so a write to a quarantined extension's scheme is refused as a non-live scheme. Whether a particular writable scheme is switched on is the extension's own setting, not part of this contract.

| Slice | PR | Exit |
|---|---|---|
| WC1 | The write contract above: `max_write_bytes` on the manifest entry through the fold; core bound, caller gate and declaration-based approval before dispatch; dispatch to the owning handler; refusal of a non-writable or non-live scheme | A whole-body write to a live writable scheme reaches the handler; a write to a non-writable scheme, a non-live scheme, or with a partial selector is refused with the handler uncalled; a body over the smaller of `max_write_bytes` and 64 KiB is refused with the handler uncalled, and an absent field applies 64 KiB; a write from a session at `SV_TASK_RECURSION_DEPTH` 1 is refused before dispatch; an effect-free declaration is judged read tier and an undeclared scheme keeps the write tool's maximum (amendment 2026-12-13); after reload the scheme still accepts writes and after quarantine it does not; `url-vocab.json`, the `Scheme` enum and the roster are unchanged. **Done.** The caller gate and the subagent_writable field landed with the second amendment (2026-12-02); `max_write_bytes`, the core bound and dispatch to the owning handler landed in PR #839 (merge `72dad9ad0e`, 2026-12-03); declaration-based approval consumption landed in PR #1009 (`b4e35a3004`, 2026-12-14). It depended on S2, S3 and S4, which have landed, and is outside Phase 2S. It is outside Phase 2S, which stays done for S1–S5 |

WC1 is named apart from the S-series so that it does not reopen Phase 2S, and apart from the X-numbers in 0058, whose X0 is this amendment and whose X1 is the `out` extension. Open points WC1 decides and records: whether `max_write_bytes` on an entry that is not `writable` is refused at manifest parse or ignored, and the handler registration shape.

## Amendment (2026-12-02, second): the subagent gate is per declaration

**Owner decision (2026-12-02, do not reopen).** The subagent exclusion for writes to extension-declared URL schemes is per declaration, not global. This amendment supersedes only the "Caller gate" bullet of the amendment above; that bullet now points here.

**Rules.**
1. A scheme entry in an extension manifest may declare `subagent_writable` (boolean, default false). Core reads it from the authenticated manifest at fold (crates/envd/src/worker.rs, fold_declared_schemes), never from runtime registration. A non-boolean is a typed manifest error (crates/ext/src/scheme.rs).
2. Core checks before dispatch, deterministically and independently of extension code (crates/envd/src/tool_url/scheme_generation.rs, admit_write_caller; called from crates/envd/src/tool_document.rs, DocumentHost::write_resource, before host::write):
   - depth 0: the write proceeds as before; the gate has no effect;
   - depth above 0, or depth-unknown (below), and the scheme does not declare subagent_writable = true: refused before dispatch;
   - depth above 0 or depth-unknown, and the scheme declares subagent_writable = true: the gate lets it through; the rest of the write contract still applies.
3. Example. out:// (ADR 0058 X1) does not declare subagent_writable and stays refused for subagents, because its body is shown to the user as a reply. A scratch-data scheme may declare it. Risk accepted by the owner: an extension can declare true on a scheme that shows things to the user; that is governed by extension trust and review, as effects already are (D5).

**Where the depth comes from (route A, option (a)).**
- omp.env.v1.ToolRestrictions gains optional uint32 recursion_depth = 8 (crates/proto/proto/omp/env/v1/env.proto). compose_kernel reads SV_TASK_RECURSION_DEPTH once (crates/driver/src/headless/kernel.rs:3071, via Kernel::with_recursion_depth) and stores the u32; roster_basis (crates/agent/src/loop.rs) copies the stored value into the roster when it is above 0. It never reads the convar per request (corrected: an earlier version said roster_basis reads it). The convar is `readonly` (crates/driver/src/subagent/settings.rs): a console or cfg script write is refused, while spawn's host write (set_in, Origin::Class, crates/driver/src/subagent/spawn.rs:1156) still sets it; tests: crates/driver/tests/subagent_depth_gate.rs and the resume test in crates/driver/src/headless/con_journal.rs. The kernel.rs:3071 link is pinned by a_subagent_ctx_composes_a_kernel_at_its_recursion_depth (crates/driver/tests/workspace_trust_gates.rs). A subagent's child reports its parent's depth plus one (crates/driver/src/subagent/spawn.rs:1124). Nested eval calls and subagents of subagents carry the same depth: the invocation writes are re-entered in every bridge task (crates/envd/src/eval/process.rs; test caller_depth_survives_a_nested_task_scope).
- A connection that announces the recursion-depth capability (crates/env/src/client.rs, RECURSION_DEPTH_CAPABILITY, in CLIENT_FEATURES) reports depth. On it an absent field is depth 0.
- A connection that does not announce it, and every extension connection, is depth-unknown (crates/envd/src/server/connection.rs, reports_recursion_depth; crates/envd/src/server/mod.rs, caller_depth). Its writes to a declared scheme are refused unless the scheme declares subagent_writable, at depth 0 as well. Its writes to undeclared unknown schemes are refused too.
- SCHEMA_REV is not bumped and stays at 31 (owner decision, 2026-12-02): the field is additive and optional, and compatibility with older clients rests only on the announced recursion-depth capability, as it does for the credential field and its capability gate (ac7518f883), not on the revision.

**Fail-open analysis (why the announcement is required).** The handshake does not refuse an old client. envd accepts any ClientHello.schema_rev from MIN_SCHEMA_REV = 4 up to its own revision (crates/envd/src/server/session.rs:1976; MIN_SCHEMA_REV at crates/envd/src/server/mod.rs:258). The environment client never compares revisions, and InvokeTool carries no revision fence. So a client built before this field reaches the new envd and leaves the field out. Without the announcement that client would read as depth 0 and pass the gate. With it, the old client never announces, so it is depth-unknown and refused. Because the revision is not bumped, such a client completes the handshake and its InvokeTool calls proceed; only its writes to declared schemes meet the gate, as depth-unknown (declared_scheme_writes_meet_the_caller_gate_over_the_wire, unannounced cases).

**Refusal.** SubagentWriteRefused (crates/envd/src/tool_url/scheme_generation.rs) has two variants, Subagent { uri, depth } and DepthUnannounced { uri }. It surfaces as a write fault through write_rejected (crates/envd/src/tool_document.rs). The second states that the client did not announce its depth. declared scheme writes are not enabled (WRITE_NOT_ENABLED) stays the text for every case the gate lets through, because dispatch is still WC1. Reads are not gated.

**Scope of this amendment.** In code: the field, its fold, the caller gate, the announcement, the depth plumbing and the tests named in the Status section. Not changed: dispatch to the owning handler, max_write_bytes, declaration-based write approval (the rest of WC1). No convar is added. Reads are unchanged.

**Trust model (second amendment).** The announcement and the depth are client-asserted: envd trusts the recursion-depth capability and the recursion_depth field that a client sends on its own connection. That is the same trust level as read_only_ceiling and plan_file in ToolRestrictions. The gate is not an independent measurement of depth. It guarantees only that a depth-unknown or subagent caller cannot reach a declared write unless the manifest says so.

**Owner decisions (2026-12-02), second amendment.**
- SCHEMA_REV is not bumped (above). Compatibility with older clients rests only on the announced capability: an unannounced connection is depth-unknown and is refused at a declared scheme unless the scheme declares subagent_writable = true.
- A client-asserted depth is accepted at the same trust level as read_only_ceiling and plan_file (decided by the owner's delegate).
- The depth-0 agent kernels that are not model-driven subagents are not subagents for this gate: adw and cleanse (composed with the console ctx), compress (a fresh Ctx::new()) and the resume-failure branch in crates/driver/src/headless/con_journal.rs (which drops the scope) pass as depth 0, exactly as before.

## Amendment (2026-12-13): approval consumption for declared-scheme writes

The owner decided three points on 2026-12-13 for the open WC1 item, declaration-based approval consumption. They are the normative form below.

- **Judgment.** A `write` to a host-owned URI is judged from its declaration before approval, through `HostResources::write_effects`. A live, writable declaration with neither fetch nor credentials judges `Effects::empty()`: the read tier, which never prompts in any approval mode. An undeclared, unwritable, fetching or credentialed target judges `None`: it keeps the write tool's declared maximum, the write tier, and is refused before the handler runs, as the WC1 contract states. The write tool declares `ARGUMENT_SCOPED_EFFECTS`, so the judgment reads the committed arguments. Every other write target keeps the maximum.
- **Pin.** The first judgment of a call pins the declaration it read (`InvocationPins`, resolver `scheme-write-declaration`): the owner and every declaration field a write depends on, or `undeclared`. `resolve_write` refuses with `WRITE_DECLARATION_CHANGED` when the declaration the write runs under differs from the pinned one: a reload with other fields, a quarantine, another owner claiming the scheme, or a scheme that appears after an undeclared judgment. A call no dispatcher judged resolves against the live declaration, as before.
- **Undeclared targets** stay at the write tier. Under a mode that asks about writes they prompt, then are refused with `declared scheme writes are not enabled`, unless the declaration became writable before the write, which the pin refuses.
- **Known cost.** A fetching or credentialed write under a mode that asks about writes prompts before its refusal. The judgment can only narrow a call, not refuse it, so the refusal stays at dispatch.
- **Grant scope.** This amendment does not choose a grant lifetime. The approver chooses it from the scopes the policy offers. The pin records which declaration the approval judged.

Exit tests: `crates/envd/tests/it/declared_scheme_write_approval.rs` (judgment, pin, refusals) and `declared_scheme_write_approval_over_the_wire` in `crates/envd/src/server/tests/probes.rs` (prompting over the wire). Tools: `write_judges_only_host_targets_through_the_documents` in `crates/tools/tests/it/write.rs`.

## Implementation gate

- Status is accepted by the owner (2026-11-11) with the conditions in the Decision record. Production change is authorized slice by slice under that record.
- D1 and D7 are recorded; S2 waits for S1.
- S1–S5 each land as one PR under ADR 0049 Phase 2S, after Phase 2 and before Phase 3.
- Phase 2S does not start Phase 3 and does not close Phase 4.
- WC1 (amendment of 2026-12-02) is authorized by the owner's acceptance of ADR 0058 O1, as one PR. It is not part of Phase 2S.

## Status in omp

**Implemented.** Decision accepted; S1–S5 complete; the write-contract amendment (2026-12-02) is accepted and WC1 has landed (PR #839, merge `72dad9ad0e`, 2026-12-03: WC1a, the `max_write_bytes` field with its parse refusal and the core byte bound, `ec28191ab6`; WC1 dispatch to CONTROL `omp.schemes.write` and the `write_effects` approval seam, `543b81f092`; on top of the caller gate and subagent_writable from the second amendment, 2026-12-02); declaration-based approval consumption by the write tool landed in PR #1009, merge `b4e35a3004` (amendment 2026-12-13); the Python `Declaration` and the FREEZE row carry `max_write_bytes`, which closes WC1).** S1 adds manifest `schemes` parsing in `crates/ext` (`crates/ext/src/scheme.rs`) and the additive `omp.schemes` in `crates/py` (`crates/py/python/omp/schemes.py`) (PR #593, inert). S2 folds live claims into an envd-owned `SchemeGeneration` that implements `HostResources` and is installed as the unknown-scheme broker for `HostUriResolver` (Option A: replace-map publish; RPC `set_host_uri_schemes` stub stays unused on chat compositions). Manifest claims carry through `ExtensionManifest` → `control_manifest_snapshot` → `configure_manifest`; `omp.schemes.register(*decls, read=None)` gates on those claims and keeps the Python builtin refuse; envd refuses built-in wire names again at fold. CONTROL `omp.schemes.read` invokes the registered read callable; `resolve_write` refuses a body over the bound with a bound error and every other write with `declared scheme writes are not enabled`. `omp.urls.schemes` is unchanged. Named test `declared_scheme_fold_refuses_builtin_and_unclaimed` plus read-body, collision, and `pr://` intact proofs live in `crates/envd/tests/it/declared_scheme_fold.rs`. S3 adds `HostUriJudgment` / `HostResources::judge` / `SchemeGeneration::is_live`, per-claim `fetch`/`credentials` flags from FREEZE capabilities + `credentials.allow`, live-only line-selector peel in `HostUriResolver::read`, and drops the blanket Host `FetchEffects { credentials: false }` (`UrlResolver::Host` delegates to `read_fetch`). `read@3` Foreign admission stays subset-safe (`None` fetch for Unknown/Undeclared). Exit proofs in `crates/envd/tests/it/declared_scheme_s3.rs`. S4 threads `scheme_generation` onto `PendingControlActivation` so hot-reload / crash `refresh_control_generation` FREEZE re-folds via `replace_owner` with the advanced CONTROL identity (same envd-owned map); adds `SchemeGeneration::clear_owner` called from `publish_host_down` and `ExtHostSupervisor::quarantine` before Shutdown (D6: not live while host is down; refused co-claimant does not auto-inherit); allowlists `omp.schemes.*` on `dispatch_extension_callback`. Exit proofs in `crates/envd/tests/it/declared_scheme_s4.rs`. S5 adds model-facing listing: `SchemeGeneration::listing_payload` served by CONTROL `omp.schemes.live` (Auxiliary domain), additive Python `omp.schemes.live()` / `LiveDeclaration` (separate from process-local `declared()`); `omp.urls.schemes` stays built-in-only. Joined conformance in `crates/envd/tests/it/declared_scheme_s5.rs` covers install, read, selector, reload, quarantine, builtin `pr://`, and listing.

Write contract: the second amendment (2026-12-02) is in code for the caller gate and subagent_writable (crates/envd/src/tool_url/scheme_generation.rs, crates/envd/src/write_scope.rs, crates/envd/src/server/mod.rs). The fold carries `max_write_bytes` and the core checks it before dispatch (WC1a, `ec28191ab6`, PR #839). Declaration-based approval consumption landed in PR #1009 (`b4e35a3004`, 2026-12-14, amendment 2026-12-13): `DocumentHost::host_write_effects` calls `HostResources::write_effects`. A write to a live writable declared scheme dispatches to CONTROL `omp.schemes.write` after the bound check (WC1, `543b81f092`, PR #839). A write to a non-writable or non-live scheme still returns `declared scheme writes are not enabled`, which `crates/envd/tests/it/declared_scheme_fold.rs` asserts. A scheme that declares fetch or credentials is refused before dispatch. With no broker, `host::write` returns `RPC host resource authority is unavailable.`

Audit 2026-12-26 (by reading code, not run): corrected the test path above (the tests live under `crates/envd/tests/it/`). `install_scheme_generation` is called by the three compositions in `crates/envd/src/server/session.rs` (`:247`, `:554`, `:892`).

## Amendment (2026-12-16): current callers and test paths

- The sentence in "Status in omp" that `HostResources::write_effects` "has no non-test caller on `omp2` `483d0ac272`" is stale. On `origin/omp2` `8460d432b4` it has non-test callers: `crates/envd/src/tool_document.rs:1688` (`host_write_effects`) and `crates/envd/src/tool_url/host.rs:158` (`write_effects`). The exit tests named in the 2026-12-13 amendment are in `crates/envd/tests/it/declared_scheme_write_approval.rs`. They were not run for this amendment.
- The declared-scheme test paths cited in "Status in omp" moved to `crates/envd/tests/it/`: `declared_scheme_fold.rs`, `declared_scheme_s3.rs`, `declared_scheme_s4.rs` and `declared_scheme_s5.rs`.

## Amendment (2026-12-16): implementation status

Owner request: check the decisions against the code. Every decision D1-D7 has code in `omp2`'s tree; the cites below were checked on 2026-12-16 against the working tree.

- **D1 (one spelling, no aliases; grammar).** `crates/py/python/omp/schemes.py:42,69,97` (grammar `^[a-z][a-z0-9+.-]*$`, lowercasing, refusal); `crates/ext/src/scheme.rs:173` (`grammar_matches`).
- **D2 (closed built-in vocabulary).** Not re-verified line by line in this pass; the built-in list is packed from `crates/tools/url-vocab.json` (`crates/tools/src/read/resolver.rs:158`).
- **D3 (served by the existing unknown-scheme fallback).** `crates/envd/src/tool_url.rs:588` (`install_unknown_fallback(UrlResolver::Host(host::HostUriResolver::new(...)))`).
- **D4 (manifest field `schemes`; fold into one generation).** `crates/envd/src/worker.rs:1559` (`fold_declared_schemes`).
- **D5 (live declarations peeled; undeclared stays opaque).** `crates/envd/src/tool_url/host.rs:122-141` (`live_read_target`, which tests `broker.judge` against `Undeclared`); `crates/envd/src/tool_url.rs:943` (`select_bytes`).
- **D6 (fold refusals: built-in wire name, collision).** `crates/envd/src/tool_url/scheme_generation.rs:186-200` (`SchemeFoldError::Builtin` and `Collision`); the refusal sites are at `:411` and `:461`.
- **D7 (built-in refusal via url-vocab).** `crates/envd/src/tool_url/scheme_generation.rs:411,461` refuse a built-in wire name; the built-in set is the `url-vocab.json` source above.

The write contract and the approval consumption are covered by the 2026-12-02 and 2026-12-13 amendments and by the 2026-12-16 caller update above; the tests named in those amendments were not run for this pass.

Implementation status: **Implemented**. Remaining work is limited to what the earlier amendments already list as open.

## References

- ADRs 0009, 0024, 0027 (amendment 2026-11-09), 0036 (amendment 2026-11-09), 0049 D2.5 and Phase 2S, and [0058](0058-context-url-schemes.md) D1a (the source of the amendment of 2026-12-02).
- `crates/tools/src/read/resolver.rs`, `crates/tools/url-vocab.json`, `crates/envd/src/tool_url.rs`, `crates/envd/src/tool_url/host.rs`, `crates/py/python/omp_rpc/host_uris.py`, `crates/rpc/src/client.rs`.
