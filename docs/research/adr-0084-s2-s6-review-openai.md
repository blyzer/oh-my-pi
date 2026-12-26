<!-- ADR 0084 S2 to S6 review, first pass (partial) -->

> Provenance: written 2026-12-26 by one read-only reviewer on an OpenAI route (the harness reported `openai-codex/gpt-6.1-terra:high`). Not a council, not an owner ruling. Copied unchanged from the session's review directory except that the reviewer's temporary worktree path is written `<worktree>`.

Route/model: not visible to this reviewer in the harness.

# ADR 0084 revision 2: S2–S6 review

## S3-1 — P1: post-route global setting is taken from the live pre-route pass, not the stack snapshot
ADR R1 (`docs/adr/0084-provider-capabilities-beyond-the-wire.md:419-421`) says the post-route pass takes “the model, provider, global and ceiling values from the snapshot.” `crates/ai/src/settings.rs:792-802` instead stores `self.model.cache_retention` into `chat.cache_scope.global` before routing and prefers that carried value after routing. If the live global differs from the stack snapshot, the request follows the live value, contrary to the specified snapshot semantics. The S3 commit message expressly acknowledges this departure. Fix by using `self.model.cache_retention` from the post-route settings snapshot while carrying only the live session value; add a test with deliberately different pre- and post-route global settings.

## S6-1 — P1: catalog cap changes explicit CachePoint behavior
R12 (`docs/adr/0084-provider-capabilities-beyond-the-wire.md:665-679`) says “Explicit `CachePoint` parts keep today's behaviour until P1-Q8 is answered”; R2 (`:442`) likewise exempts explicit parts from Off, ceiling and route flag. `crates/ai/src/codec/anthropic.rs:1571,1815-1819,1961-1993` instead applies the lower catalog cap to *all* marked anchors, drains explicit ones before checking whether automatic TTL is enabled, and therefore drops previously retained explicit markers when the cap is below four—even with Off or no setting. The S6 commit acknowledges that explicit markers beyond the lower cap are dropped, but its “caps the automatic markers” wording does not capture this behavioral change. Fix by preserving the existing explicit-marker budget of four and using the lower catalog cap only to limit automatic placement, pending an owner decision; test Off and unset with explicit markers and a cap below four. The owner's R4 wording should be reconciled if the total cap is intended to bind explicit parts.

## S3-2 — P1: Bedrock silently substitutes out-of-set TTL literals
R3 (`docs/adr/0084-provider-capabilities-beyond-the-wire.md:448-461`) accepts only `5m` and `1h` for Bedrock and requires “a literal the route does not accept” to produce `Substituted {from, to}`. Bedrock lowering (`crates/ai/src/codec/bedrock.rs:570-605`) uses only the derived retention class, never examines `request.cache_scope.ttl`, and makes no TTL-literal substitution record; e.g. a scoped `24h` becomes a 1h cache point on a capable model without the required record, while `30m` becomes the default point silently. The S3 diff for this codec adds no literal handling. Fix by recording the requested literal and actual class mapping whenever a cache point is sent, including unsupported-long cases, and add exact-payload-and-adjustment tests. Chat likewise has no `ttl_literal_substitution` call (`crates/ai/src/codec/openai_chat.rs:601-627`); its no-literal route needs explicit examination and tests.

## S4-1 — P0: Short ceiling is bypassed by adapter retention on both OpenAI codecs
R5 (`docs/adr/0084-provider-capabilities-beyond-the-wire.md:488-511`) requires the short ceiling to block automatic `24h` retention; codecs enforce the limit even over caller intent. `crates/ai/src/codec/mod.rs:1423-1433` lowers only `ChatRequest.cache_retention`, not adapter options. Responses then prefers `self.options.prompt_cache_retention` unconditionally whenever the limit is not Off (`crates/ai/src/codec/openai_responses.rs:3184-3200`), and suppresses the adjustment when that option exists (`:4279-4282`). Chat likewise copies the adapter's retention into `prompt_cache_options` (`crates/ai/src/codec/openai_chat.rs:601-611,1930-1936`), stripping it only under Off. Thus a short ceiling with an adapter value `24h` sends the long field, silently, including when request retention is unset. Fix by enforcing the ceiling against adapter-supplied cache retention before constructing either wire body, with a typed rejection for required long values or a recorded short substitution where appropriate. Add exact end-to-end tests for both codecs with adapter `24h`, short ceiling, and both unset and preferred long request retention.

## S2-1 — P0: Responses sends affinity cache session header under Off
R2 (`docs/adr/0084-provider-capabilities-beyond-the-wire.md:432-441`) requires no automatic cache field and strips the affinity key under Off, including the route flag. Although body lowering honors Off, `crates/ai/src/codec/openai_responses.rs:4238,4290-4295` unconditionally constructs the cache session header from `context.affinity.prompt_cache` and the route header policy, without checking `limited.cache_limit`. A route with that header enabled therefore still sends the affinity key with Off or `disable_prompt_caching`; telemetry even records the header as key-sent. Fix by gating header construction on the effective limit, and test actual encoded headers (not only JSON) for both Off sources. The S2 commit's claim that Responses sends no key under Off is not true for this route configuration.

## S4-2 — P1: identical dropped-marker records are lost before the execution receipt
R8 (`docs/adr/0084-provider-capabilities-beyond-the-wire.md:553-565`) assigns field-level records to the codec on `ExecutionReceipt.adjustments`, and S4 claims each marker is recorded. The codec creates one identical `BudgetExceeded` adjustment per removed anchor (`crates/ai/src/codec/anthropic.rs:1839-1862`), but `crates/ai/src/provider/builtin.rs:1875-1882` inserts each only if the receipt does not already contain it. Thus two removed markers yield one execution adjustment, and the driver's copy (`crates/agent/src/loop.rs:5437-5443`) cannot recover the second. `crates/ai/src/layer/mod.rs:477-481` has another equality-based merge that can collapse them. Fix by preserving event multiplicity or by recording a count/anchor identity with an explicit retry-safe merge; test multiple drops through provider execution and journal, not only codec-local adjustments. The S4 commit's “each dropped marker” claim is unsupported at the receipt boundary; S5's commit message acknowledges this limitation.

## S5-1 — P1: named key-presence test does not exercise key detection
`cache_key_sent_records_presence_not_value` (`crates/journal/src/data.rs:1200-1218`) constructs `cache_key_sent: true` by hand and tests serialization and string rejection. It checks that the field cannot store the value, but it would still pass if every codec reported false, or reported true without a key. R7 (`docs/adr/0084-provider-capabilities-beyond-the-wire.md:543-549`) requires the codec to report the actual field and the journal to carry its presence. The driver test (`crates/driver/src/headless/kernel.rs:6659-6682`) uses a scripted provider report and tests copying, not actual encoder detection. Fix by adding codec-to-receipt cases for present/absent keys, adapter keys and header keys, asserting the key value is absent from serialized telemetry.

## R11 test inventory (existence, not a full quality audit)

Each listed name was found by function declaration in the detached checkout. Existence is not evidence of non-vacuity; only selected tests were examined as indicated below. This is not a substitute for the requested complete test-by-test audit.

### S2
- `cache_none_sets_limit_off_and_leaves_retention_unset`: crates/ai/src/settings.rs:1745
- `cache_legacy_none_import_sets_limit_off`: crates/driver/src/legacy_settings.rs:743
- `cache_off_adds_no_routing_requirement`: crates/ai/src/router.rs:1917
- `cache_off_request_routes_to_model_without_prompt_caching`: crates/ai/src/router.rs:1944
- `anthropic_cache_off_body_equals_unset_body`: crates/ai/src/codec/anthropic.rs:4260
- `anthropic_disabled_route_places_no_markers`: crates/ai/src/codec/anthropic.rs:4738
- `anthropic_require_short_under_off_rejects_before_send`: crates/ai/src/codec/anthropic.rs:4761
- `bedrock_cache_off_places_no_cache_point`: crates/ai/src/codec/bedrock.rs:3087
- `bedrock_disabled_route_places_no_cache_point`: crates/ai/src/codec/bedrock.rs:3123
- `responses_cache_off_sends_no_cache_field`: crates/ai/src/codec/openai_responses.rs:4571
- `responses_require_session_under_off_rejects_before_send`: crates/ai/src/codec/openai_responses.rs:4776
- `chat_cache_off_without_adapter_options_sends`: crates/ai/src/codec/openai_chat.rs:5002
- `chat_cache_off_strips_adapter_key_and_retention`: crates/ai/src/codec/openai_chat.rs:5026

### S3
- `cache_scope_precedence_is_session_then_model_then_provider_then_global`: crates/ai/src/settings.rs:1840
- `cache_session_scope_inherit_falls_through`: crates/ai/src/settings.rs:1880
- `cache_caller_intent_beats_every_scope`: crates/ai/src/settings.rs:1902
- `cache_scoped_settings_are_not_project_settable`: crates/ai/src/settings.rs:1941
- `cache_exact_model_key_beats_provider_wildcard`: crates/ai/src/settings.rs:1964
- `cache_scoped_key_rejects_role_key_and_bare_wildcard`: crates/ai/src/settings.rs:1984
- `cache_model_key_long_beats_global_short_after_routing`: crates/ai/src/settings.rs:2028
- `cache_session_value_set_after_stack_build_reaches_post_route_pass`: crates/driver/src/headless/kernel.rs:6359
- `cache_session_variable_round_trips_through_resume`: crates/driver/src/headless/con_journal.rs:1141
- `anthropic_ttl_literal_outside_route_set_is_substituted`: crates/ai/src/codec/anthropic.rs:4793
- `responses_ttl_literal_outside_route_set_is_substituted`: crates/ai/src/codec/openai_responses.rs:4603

### S4
- `cache_ceiling_clamps_session_and_model_scopes`: crates/ai/src/settings.rs:2101
- `cache_ceiling_most_restrictive_entry_wins`: crates/ai/src/settings.rs:2155
- `cache_ceiling_key_accepts_bare_wildcard`: crates/ai/src/settings.rs:2047
- `cache_limit_and_ceiling_apply_over_caller_intent`: crates/ai/src/settings.rs:2199
- `anthropic_long_under_short_ceiling_substitutes_5m_and_records`: crates/ai/src/codec/anthropic.rs:4847
- `anthropic_require_long_under_ceiling_rejects_before_send`: crates/ai/src/codec/anthropic.rs:4906
- `anthropic_markers_over_budget_are_recorded`: crates/ai/src/codec/anthropic.rs:4930
- `bedrock_prefer_long_unsupported_is_recorded`: crates/ai/src/codec/bedrock.rs:3150
- `responses_long_unsupported_is_recorded`: crates/ai/src/codec/openai_responses.rs:4667
- `chat_prefer_retention_without_adapter_option_is_recorded`: crates/ai/src/codec/openai_chat.rs:5061

### S5
- `turn_receipt_cache_fields_round_trip_and_default`: crates/journal/src/data.rs:1118
- `cache_hit_and_miss_derive_from_receipt`: crates/journal/src/data.rs:1156
- `cache_key_sent_records_presence_not_value`: crates/journal/src/data.rs:1200
- `cache_miss_is_unknown_without_cache_read_field`: crates/journal/src/data.rs:1224
- `cache_ratio_leaves_out_unreported_writes`: crates/journal/src/data.rs:1243
- `driver_copies_cache_adjustments_into_cache_omissions`: crates/driver/src/headless/kernel.rs:6577

### S6
- `anthropic_marker_cap_follows_catalog_maximum`: crates/ai/src/codec/anthropic.rs:5010
- `anthropic_marker_cap_is_four_without_catalog_value`: crates/ai/src/codec/anthropic.rs:5115

Not expected yet: `responses_breakpoint_12h_exact_payload`, `bundled_anthropic_models_keep_auto_markers`, and `anthropic_cache_long_unsupported_is_recorded_or_rejected` are owner-gated in R11. The superseded provider-first precedence name is not required. Draft item 8 was not inventoried in this pass.

## S2-2 — P1: named routing test only negotiates, it does not route
`cache_off_request_routes_to_model_without_prompt_caching` (`crates/ai/src/router.rs:1944-1980`) constructs a model, calls `extract_requirements`, `catalog_capability_evidence` and `negotiate`, and asserts the negotiation result. It never invokes the router or asserts the selected route/model. It is not vacuous as a negotiation test, but it does not establish the behavior its R11 name promises. Fix by exercising the actual routing API with an eligible no-cache model and asserting that model/route is selected, while retaining the required-caching negative control.

## Selected test-quality observations

- S2: `cache_off_adds_no_routing_requirement` (`router.rs:1917-1937`) has both an Off negative assertion and a Short positive control; it is not vacuous for requirement extraction. The separate route test is narrower than its name (S2-2). `responses_cache_off_sends_no_cache_field` (`openai_responses.rs:4571-4595`) checks the body fields but calls `encode_chat` rather than the full `Codec::encode`, so it misses S2-1's session header.
- S3: `cache_session_value_set_after_stack_build_reaches_post_route_pass` (`driver/src/headless/kernel.rs:6359-6428`) checks a live session value against a model key and snapshot. Its additional global assertion explicitly requires the divergence in S3-1; it is non-vacuous but inconsistent with R1's snapshot wording.
- S4: codec-local marker tests do not establish receipt-level multiplicity; see S4-2. The named short-ceiling Anthropic tests do not exercise adapter-provided retention on OpenAI codecs, the case in S4-1.
- S5: the driver test checks an exact list of scripted reason IDs and journaled state (`driver/src/headless/kernel.rs:6659-6685`); it is meaningful for copying, not for real codec production or duplicate records. The named key test has the gap in S5-1.
- S6: `anthropic_marker_cap_follows_catalog_maximum` (`anthropic.rs:5010-5090`) checks exact marker positions across caps including 0, 4 and above 4; it is non-vacuous, but also asserts the explicit-marker behavior challenged in S6-1. `anthropic_marker_cap_is_four_without_catalog_value` (`anthropic.rs:5115-5153`) checks body equality for absence versus four and asserts catalog assumptions.

## Rule and default-path assessment — incomplete

This is a partial, text-only review, **not** a complete certification of every applicable rule, delta-table row, test assertion, or commit-message claim. The table identifies what was established; “unverified” is not a pass. Source line references throughout refer to the detached checkout at `5a0803ea1a`; commit diffs and messages were sampled, not exhaustively audited. No builds or tests were run.

| Slice | Applicable focus | Established / remaining |
|---|---|---|
| S2 | R2; R5 Off rejection; R10 rows 1–6, 18, 22; R11–R12 | Off's body stripping and requirement extraction have focused tests, but R2 is violated on the session-header path (S2-1); routing test gap S2-2. Remaining rules and all edge cases unverified. |
| S3 | R1, R3; R10 rows 7, 19–21; R11–R12 | R1 snapshot divergence S3-1; R3 Bedrock literal-record gap S3-2. Other precedence, validation, route classes and resume behavior not exhaustively verified. |
| S4 | R5, R8; R10 rows 8–11, 17–18; R11–R12 | Short ceiling bypass S4-1 and record-loss S4-2; other cases unverified. |
| S5 | R7, R8; R10 row 12; R11–R12 | Driver-copy and serialization tests examined; S5-1 identifies a named-test gap. State, all decoders, ratios and all receipt paths remain unverified. |
| S6 | R4 item 3; R2/R12 explicit-part exception; R10 row 14; R11–R12 | Cap/default implementation and two tests examined; S6-1 identifies conflict with explicit-part preservation. Remaining integration paths unverified. |

**Unset path:** no comprehensive byte-for-byte comparison against pre-S2 was performed. In particular, S6-1 establishes a changed unset-retention body for explicit markers on a route with a catalog cap below four; whether other unset-path bytes change is unverified. R10's expected changes on configured cases must not be confused with the no-setting regression requirement.

## Verdicts and finding counts

- **S2: UNSOUND** — P0: 1, P1: 1, P2: 0.
- **S3: UNSOUND** — P0: 0, P1: 2, P2: 0.
- **S4: UNSOUND** — P0: 1, P1: 1, P2: 0.
- **S5: NOT DETERMINED** — P0: 0, P1: 1, P2: 0; the partial review is insufficient to choose SOUND versus SOUND-WITH-FIXES versus UNSOUND.
- **S6: UNSOUND** — P0: 0, P1: 1, P2: 0; subject to resolving the noted ADR wording tension.

**Total findings:** P0: 2; P1: 6; P2: 0. These counts cover only findings recorded here and do not imply absence of further defects.
