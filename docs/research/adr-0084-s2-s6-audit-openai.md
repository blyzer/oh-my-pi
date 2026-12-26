<!-- ADR 0084 S2 to S6 follow-up audit (partial) -->

> Provenance: written 2026-12-26 by one read-only reviewer on an OpenAI route (the harness reported `openai-codex/gpt-6.1-terra:high`). Not a council, not an owner ruling. Copied unchanged from the session's review directory except that the reviewer's temporary worktree path is written `<worktree>`.

# ADR 0084 revision 2 — follow-up audit (incomplete)

Scope requested: S2–S6 and fixes 8978d750d7 and 407eba8fef. Code inspected in `<worktree>` at HEAD `4f4139dcc8`. I read the previous report. This is a **partial review, not a complete rule-by-rule, test-by-test, or default-body audit**. No tests were run. The findings and severity counts in the earlier report are not repeated here.

## Prior fix assessment

- Earlier Responses Off/session-header P0: **the identified path is fixed**: `crates/ai/src/codec/openai_responses.rs:4305-4314` gates the header on the effective limit; `:4826` names a full-codec regression test. This is a source inspection, not a test execution or proof covering every transport.
- Earlier OpenAI adapter-retention/short-ceiling P0: **the identified 24h paths are fixed**: `crates/ai/src/codec/openai_chat.rs:633-646` and `crates/ai/src/codec/openai_responses.rs:4280-4297` use the shared substitution check at `crates/ai/src/codec/mod.rs:1474-1489`; tests begin at `openai_chat.rs:5155` and `openai_responses.rs:4888`. Full completeness across all possible adapter values and routes was not established.
- Devin and Codex: **fix completeness not established**. Devin now folds the route limit and omits its automatic protobuf option for Off (`crates/ai/src/codec/devin.rs:501-504,581-582`). Codex folds the limit and applies a short-ceiling adapter check (`crates/ai/src/codec/openai_codex.rs:1016-1039`); tests include `:1386` and `:1405`. These observations are not a complete audit of their request paths.

## Rule-by-rule status

This is not a complete examination of all deviations; references are code evidence for observations only.

| Rule | Owner | Status |
|---|---|---|
| R1 settings scope and precedence | S3 | Not fully verified. The previously reported snapshot issue remains visible at `crates/ai/src/settings.rs:791-803`. |
| R2 automatic-cache Off | S2 | Partially verified; the previously reported Responses header path is gated. Explicit marker exception is implicated by R12; the earlier S6 finding remains visible in `crates/ai/src/codec/anthropic.rs:1972-2007`. |
| R3 TTL classes, literals, substitutions | S3 | Not fully re-audited after fixes; cannot claim compliance. |
| R4 deterministic placement and catalog cap | S6 marker-cap half | Partially inspected; cap is passed at `crates/ai/src/codec/anthropic.rs:1582` and computed at `:1823-1830`. Full placement and exemption compliance not established. |
| R5 retention ceiling | S4 | Partially verified; OpenAI 24h adapter paths described above now call the substitution helper. Full coverage not established. |
| R6 cache-key contract | S2, S5 | Partially verified: Responses session header is gated on Off at `crates/ai/src/codec/openai_responses.rs:4305-4314`. Other producer and route paths not fully checked. |
| R7 cache telemetry and ratio | S5 | Not fully verified; S5 verdict cannot be determined from the present examination. |
| R8 omission records | S4, S5 | Not fully verified. Earlier receipt-deduplication issue remains visible at `crates/ai/src/provider/builtin.rs:1880`; no end-to-end multiplicity check performed. |
| R12 authorized slices and explicit-marker preservation | S2–S6 | Not fully verified. The existing explicit-marker behavior remains affected by catalog cap in `crates/ai/src/codec/anthropic.rs:1994-2007`, as previously reported. |

## Test quality

The prior review includes an inventory of R11 test names and limited observations; it explicitly does not constitute the requested per-test audit. I have not completed the vacuity, surviving mutation, and wire/journal-output assessment for every named test. The fix tests located above have not been run and naming them is not evidence that they catch all relevant mutations.

## Default bodies

Comparison base is `807377af76^`; target is HEAD. No comprehensive byte-for-byte verification was completed. For Gemini, the direct codec diff adds `prompt_cache: None` to encoded metadata and default request fields at `crates/ai/src/codec/gemini.rs:2389-2392,2469-2475,2661-2664`; it does not itself change Gemini serialization. This alone does **not** establish whole-path body identity, because shared logic was not exhaustively compared. The other six requested codecs have not been fully compared. In particular, the previously reported explicit-marker/cap case prevents an unconditional identity claim for Anthropic.

## Slice verdicts and severity counts

A full verdict for any slice is not justified by this partial follow-up. S5 remains **undetermined**; I cannot responsibly choose SOUND, SOUND-WITH-FIXES, or UNSOUND without completing its telemetry and tests audit. The previous review's other verdicts are historical and must not be represented as a fresh complete assessment of HEAD. **New findings:** none established; this is not a zero-defect conclusion. The prior severity totals are not current counts after fixes; no complete current severity totals are available.

## Follow-up default-path comparisons (source comparisons, not executed byte tests)

- **Anthropic:** change on routes whose catalog maximum is below four: unset requests with explicit cache markers can lose markers; see the prior S6 finding. Base `anthropic.rs:1530-1534,1770,1857-1880`; HEAD `anthropic.rs:1582,1823-1830,1972-2007`. With no route flag, no ceiling, default cap four, the inspected automatic TTL and budget logic follow the old branch; this is not an exhaustive equivalence proof for all request bodies.
- **Bedrock:** no change to bytes sent on the inspected Unset path with no route Off flag or ceiling: old `bedrock.rs:494-579,645-658`, HEAD `bedrock.rs:501-605,680-705`; the shared limiter is a no-op for Unlimited/Unset, and the new reporting values do not enter the serialized `wire`. Route Off is a separate catalog flag, not an unconfigured setting.
- **Responses:** with no effective limit and no route flag, no body change found on inspected Unset lowering and serialization: base `openai_responses.rs:3171-3200,4129-4183`, HEAD `openai_responses.rs:3181-3240,4237-4319`. With `disable_prompt_caching` set in the route, adapter-supplied `prompt_cache_retention` is now omitted even if the user configured no cache setting (`:3184-3199`); the affinity session header is also omitted (`:4305-4314`). Thus unconditional byte identity is not established.
- **OpenAI Chat:** with Unlimited and no route flag, no body change found for Unset on inspected lowering and encoder paths: base `openai_chat.rs:489-495,585-590,662-710`, HEAD `openai_chat.rs:491-511,603-648,717-768`. With a route Off flag, adapter-provided `prompt_cache_key` and `prompt_cache_options` now disappear even with Unset (`:603-612`), a wire-body change relative to base.
- **OpenAI Codex:** no body change found for Unset, Unlimited and a route without Off, on inspected paths: base `openai_codex.rs:1006-1017,1064-1106` and Responses base `openai_responses.rs:3171-3200`; HEAD `openai_codex.rs:1010-1041,1088-1132` and Responses `openai_responses.rs:3181-3240`. With route Off, the shared Responses lowering now removes adapter retention and automatic key fields; hence this is not unconditional identity.
- **Devin:** no change to bytes on inspected Unset/Unlimited route without Off: base `devin.rs:496-500,572-580`; HEAD `devin.rs:501-504,571-584` still inserts the same ephemeral protobuf option. If the route has `disable_prompt_caching`, the option field is now absent, changing the protobuf bytes despite no user cache setting.
- **Gemini:** direct codec changes do not change the request serialization: base `gemini.rs:2389,2468-2470,2658`, HEAD `gemini.rs:2389-2392,2469-2475,2661-2664`. Shared-path equality has not been proved, so no full wire-byte identity claim is made.

## R11 test-quality follow-up

All tests below **exist** at the cited HEAD file and line. “Intermediate” means a settings object, lowerer, negotiation result, or hand-built receipt rather than the complete transport/journal path. “Not vacuous” means its assertions can fail for at least one relevant implementation mutation; it does not imply complete coverage. Mutations are reasoned examples, not executed mutation tests.

### S2
- `cache_none_sets_limit_off_and_leaves_retention_unset` (`crates/ai/src/settings.rs:1745`): not vacuous; intermediate. Misses a codec ignoring `cache_limit`.
- `cache_legacy_none_import_sets_limit_off` (`crates/driver/src/legacy_settings.rs:743`): not vacuous; imported setting and intermediate request. Misses a codec ignoring Off.
- `cache_off_adds_no_routing_requirement` (`crates/ai/src/router.rs:1917`): not vacuous; extracted requirements, not routing or wire. Misses router selection ignoring negotiation.
- `cache_off_request_routes_to_model_without_prompt_caching` (`crates/ai/src/router.rs:1944`): not vacuous; negotiation only, not real route selection. Misses router choosing a different model.
- `anthropic_cache_off_body_equals_unset_body` (`crates/ai/src/codec/anthropic.rs:4271`): not vacuous; serialized lowered body, not full codec headers. Misses route flag being ignored by the full encoder.
- `anthropic_disabled_route_places_no_markers` (`anthropic.rs:4749`): not vacuous; full encoded body. Misses an Off session setting being ignored with route flag false.
- `anthropic_require_short_under_off_rejects_before_send` (`anthropic.rs:4772`): not vacuous; codec error, no wire. Misses rejecting Require(Long) incorrectly under Short.
- `bedrock_cache_off_places_no_cache_point` (`bedrock.rs:3094`): not vacuous; serialized body. Misses ignoring the route Off flag.
- `bedrock_disabled_route_places_no_cache_point` (`bedrock.rs:3130`): not vacuous; serialized body. Misses ignoring an explicit Off limit on an enabled route.
- `responses_cache_off_sends_no_cache_field` (`openai_responses.rs:4590`): not vacuous; intermediate `encode_chat` structure, not full transport. Misses unconditionally sending a cache session header.
- `responses_require_session_under_off_rejects_before_send` (`openai_responses.rs:4795`): not vacuous; full codec rejection, no wire body. Misses leaking a header for an accepted Off request.
- `chat_cache_off_without_adapter_options_sends` (`openai_chat.rs:5031`): not vacuous; full encoded JSON. Misses leaking adapter-provided keys, since no adapter options supplied.
- `chat_cache_off_strips_adapter_key_and_retention` (`openai_chat.rs:5055`): not vacuous; full encoded JSON. Misses route-flag Off if explicit limit handling remains correct.

### S5
- `turn_receipt_cache_fields_round_trip_and_default` (`crates/journal/src/data.rs:1118`): not vacuous; serialized hand-built receipt, not driver-produced journal. Misses driver dropping the fields before journaling.
- `cache_hit_and_miss_derive_from_receipt` (`data.rs:1156`): not vacuous; hand-built receipt and its serialized form. Misses any codec misreporting actual cache state.
- `cache_key_sent_records_presence_not_value` (`data.rs:1200`): not vacuous for serde privacy/shape; hand-built receipt, not encoder. Misses every codec reporting `key_sent=false` for all requests.
- `cache_miss_is_unknown_without_cache_read_field` (`data.rs:1224`): not vacuous; hand-built receipt calculation. Misses a route incorrectly advertising read support.
- `cache_ratio_leaves_out_unreported_writes` (`data.rs:1243`): not vacuous; hand-built receipt calculation. Misses decoder storing an incorrect cache-read count.
- `driver_copies_cache_adjustments_into_cache_omissions` (`crates/driver/src/headless/kernel.rs:6577`): not vacuous; reads real journal generated from a scripted receipt, not real codec output. Misses codec dropping an adjustment before receipt construction.

### S3
- `cache_scope_precedence_is_session_then_model_then_provider_then_global` (`settings.rs:1840`): not vacuous; settings intermediate. Misses codec ignoring resolved retention.
- `cache_session_scope_inherit_falls_through` (`settings.rs:1880`): not vacuous; settings intermediate. Misses broken persistence of the session value.
- `cache_caller_intent_beats_every_scope` (`settings.rs:1902`): not vacuous; settings intermediate. Misses wire lowering ignoring caller intent.
- `cache_scoped_settings_are_not_project_settable` (`settings.rs:1941`): not vacuous; config validation intermediate. Misses other prohibited project settings being accepted.
- `cache_exact_model_key_beats_provider_wildcard` (`settings.rs:1964`): not vacuous; settings intermediate. Misses session key overriding caller intent.
- `cache_scoped_key_rejects_role_key_and_bare_wildcard` (`settings.rs:1984`): not vacuous; settings validation intermediate. Misses malformed keys outside the examples.
- `cache_model_key_long_beats_global_short_after_routing` (`settings.rs:2028`): not vacuous; resolved setting intermediate. Misses post-route snapshot discrepancy when pre- and post-route globals differ.
- `cache_session_value_set_after_stack_build_reaches_post_route_pass` (`crates/driver/src/headless/kernel.rs:6359`): not vacuous; settings/post-route intermediate. Misses incorrect serialized provider request after resolution.
- `cache_session_variable_round_trips_through_resume` (`crates/driver/src/headless/con_journal.rs:1141`): not vacuous; journal/resume state, not provider wire. Misses codec ignoring the resumed value.
- `anthropic_ttl_literal_outside_route_set_is_substituted` (`anthropic.rs:4804`): not vacuous; checks encoded body/adjustment. Misses Bedrock literal substitutions being silent.
- `responses_ttl_literal_outside_route_set_is_substituted` (`openai_responses.rs:4622`): not vacuous; intermediate Responses request and adjustments, not final transport. Misses full encoder dropping the resulting adjustment.

### S4
- `cache_ceiling_key_accepts_bare_wildcard` (`settings.rs:2047`): not vacuous; config intermediate. Misses codec ignoring ceiling.
- `cache_ceiling_clamps_session_and_model_scopes` (`settings.rs:2101`): not vacuous; settings intermediate. Misses adapter retention bypassing ceiling.
- `cache_ceiling_most_restrictive_entry_wins` (`settings.rs:2155`): not vacuous; settings intermediate. Misses codec ignoring result.
- `cache_limit_and_ceiling_apply_over_caller_intent` (`settings.rs:2199`): not vacuous; settings intermediate. Misses OpenAI adapter options bypassing ceiling.
- `anthropic_long_under_short_ceiling_substitutes_5m_and_records` (`anthropic.rs:4858`): not vacuous; full encoded body and codec records. Misses provider deduplicating records after encoding.
- `anthropic_require_long_under_ceiling_rejects_before_send` (`anthropic.rs:4917`): not vacuous; codec error. Misses an OpenAI codec ignoring the same ceiling.
- `anthropic_markers_over_budget_are_recorded` (`anthropic.rs:4941`): not vacuous; encoded body and codec records. Misses receipt-level deduplication after the codec.
- `bedrock_prefer_long_unsupported_is_recorded` (`bedrock.rs:3157`): not vacuous; encoded body and codec records. Misses post-codec receipt dropping the adjustment.
- `responses_long_unsupported_is_recorded` (`openai_responses.rs:4686`): not vacuous; encoded body/records. Misses dropping adjustments when making a provider receipt.
- `chat_prefer_retention_without_adapter_option_is_recorded` (`openai_chat.rs:5090`): not vacuous; serialized codec body/records, not provider receipt. Misses losing records in receipt processing.

### S6 marker-cap half
- `anthropic_marker_cap_follows_catalog_maximum` (`anthropic.rs:5021`): not vacuous; serialized lowered body and positions. Misses loss of duplicate `BudgetExceeded` records after encoding.
- `anthropic_marker_cap_is_four_without_catalog_value` (`anthropic.rs:5126`): not vacuous; lowered body plus catalog policy. Misses a route flag being ignored at the full codec boundary.

### Owner-gated tests
`responses_breakpoint_12h_exact_payload`, `bundled_anthropic_models_keep_auto_markers`, and `anthropic_cache_long_unsupported_is_recorded_or_rejected` are not required yet by R11; they were not assessed as failures. The superseded precedence name is likewise not required.

## Follow-up fix and slice verdicts

The formerly reported Bedrock literal-recording path is now addressed where automatic cache points are emitted (`crates/ai/src/codec/bedrock.rs:596-604`); I did not establish full completeness for every literal/ceiling interaction. The earlier P0 fixes were assessed narrowly above, not proved for every possible route. The following are **provisional, evidence-bounded review verdicts**, not comprehensive certifications:

| Slice | Verdict | Basis |
|---|---|---|
| S2 | **SOUND-WITH-FIXES** | The reported Responses header defect is addressed; the named routing test still checks negotiation rather than selection (`router.rs:1944`). Other codec coverage remains incomplete. |
| S3 | **UNSOUND** | The previously reported global snapshot issue remains (`settings.rs:791-803`). The formerly reported Bedrock literal path has a fix at `bedrock.rs:596-604`; completeness not established. |
| S4 | **UNSOUND** | The previously reported receipt adjustment multiplicity issue remains (`provider/builtin.rs:1880`). The earlier adapter ceiling cases have source fixes. |
| S5 | **SOUND-WITH-FIXES** | The named key-presence test still builds its receipt by hand (`journal/src/data.rs:1200`); additional codec tests exist but do not replace a complete codec-to-journal test. No new runtime S5 defect has been established here; other decoders and ratios remain incompletely checked. |
| S6 marker-cap half | **UNSOUND** | The earlier explicit-marker exception issue remains (`anthropic.rs:1994-2007`), subject to the ADR wording tension identified in the earlier review. |

**Known previously reported issues remaining, provisional count:** P0 0, P1 5, P2 0, counting the previous report's issues once each and treating its Bedrock literal issue and both P0 paths as addressed on the specific paths inspected. The P1 total includes the prior routing-test and key-presence-test gaps, the snapshot issue, adjustment multiplicity, and marker-cap exception. This is **not** a count of all defects: it assumes no uninspected regression or incomplete fix. No new finding is claimed by this follow-up. Counts are not severity reassessments of each issue and are subject to the prior report's qualifications.

**Still not checked:** exhaustive R1–R8/R12 compliance and all deviations; all shared-code and transport interactions for each Unset body; all values and route/adapter combinations in the two P0 and Devin/Codex fixes; execution of the named tests; actual mutation testing; producer-to-provider-to-journal telemetry and duplicate adjustment propagation; gated tests and slices. Thus the rule table above remains incomplete, the default comparisons are source-level only, and all verdicts carry these limitations.
