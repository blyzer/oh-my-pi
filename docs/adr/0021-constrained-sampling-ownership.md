# 0021. Inference owns strict-schema budgets and grammar dialects

Status: accepted
Date: 2026-09-02
Area: inference

## Context

Constrained sampling was one of the first features added to omp v1's fork of pi:

```diff
+   strict?: boolean;
+   customFormat?: { syntax: "lark" | "regex"; definition: string };
+   customWireName?: string;
```

pi followed months later with LARK and strict support, exposed as an opaque structure the provider
layer passes through. Two system-wide constraints make a pass-through insufficient:

1. **Strict-schema capacity is a shared budget.** Many providers cap the number of strict schemas
   per request. Enough independently authored extensions each setting `strict: true` make the
   provider reject every request, and the user has no way to find which plugin to patch except
   binary search.
2. **Grammar dialect is provider-specific.** A LARK grammar handed to every provider is itself
   invalid on most of them; Anthropic has never parsed one, Google rejects half of JSON Schema. An
   extension cannot maintain that map because the user may route the same model through a native
   host, a proxy, or a custom provider — routing is user-controlled, not extension-controlled.

pi's answer was a large per-provider constraint document (`CONSTRAINTS.md`, 168 lines) plus schema
utilities, and it still let three independent extensions brick a request nobody could debug
(`docs/py/13-inference.md`).

## Decision

Constraint declarations are intents; the inference layer owns everything between the intent and
the wire.

1. An extension or tool declares **intent** only: strictness, an optional grammar
   (`{ syntax: lark | regex, definition }`), and a priority. It NEVER declares a wire format.
2. Inference owns, in order:
   - **capability detection** — does this route enforce strict schemas or this grammar syntax
     (catalog data, 0017; `unknown` is not "yes");
   - **the budget** — per-route ceilings on advertised tools and strict-schema slots, spent in
     priority order across every registration, stable for a given registration set so a prompt
     prefix does not churn;
   - **dialect normalization** — the schema is rewritten once per provider flavor before emission;
   - **fallback** — when capability or budget is absent, the tool ships as plain JSON Schema and
     charitable client-side decoding validates the result (0020);
   - **surfacing** — invalid output is repaired where unambiguous and otherwise returned to the
     model as a structured, retryable error.
3. Every degradation is a receipted adjustment (`Dropped`, with a typed reason such as
   `catalog.strict-schema-unsupported` or `catalog.grammar-unsupported`), never a silent change.
4. An intent that can never be satisfied (`on_unsupported=ERROR` on a device that cannot reach the
   wire) is a declaration-time error, not a runtime surprise. *(Amended 2026-12-16: the refusal is
   raised at lowering time, see the amendment below.)*

## Consequences

- A user adding a tenth strict extension does not brick the harness; the lowest-priority intents
  degrade with a visible receipt.
- The same tool works through a native host, a proxy, and a custom provider without the extension
  knowing which; the dialect layer chooses.
- Prohibited: `strict`, `customFormat`, or a wire name as raw fields on a tool definition;
  provider-name checks in extensions to decide whether to send a grammar.
- Cost accepted: an intent may be honored one turn late or not at all when the budget is full; a
  stable prefix is worth more than one turn of strictness.

## Status in omp

Audit 2026-12-26 (by reading code, not run): the strict-schema budget is not wired in production. The only production `RouteFacts::lowering_caps` hardcodes `maximum_strict: None` (`crates/contract/src/director.rs:297-303`), the other non-test caller of `advertise_selected` does the same (`crates/serve/src/inference.rs:2425-2431`), and `ConstraintBudgetCaps` / `ConstraintBudget::assign` (`crates/ai/src/plan.rs`) are constructed only by that file's tests. So the strict-cap priority order and `strict-schema-budget` outcomes below are proved at the registry, but no production route triggers them. The tool-count cap is wired (`crates/driver/src/headless/kernel.rs:3896`).

**Status: Partially implemented.** Intents, budgets and typed `Dropped` adjustments exist; end-to-end proof across all grammar dialects was missing; an offline proof now exists (see the 2026-12-15 bullet below), and a live-provider proof is still missing. (Verified 2026-10-04 against `omp2` at `083b38fe7d`.) (Evidence re-read 2026-12-16 against `docs/adr-ledger-1215` at `73f19cff4c`; every claim below was re-checked in source there, and `path:line` is at that commit, not re-pinned to `omp2`. Tests were not re-run for this edit; the STATUS.md seal records the run.)

- Budgeting and lowering: `ConstraintBudgetCaps { maximum_tools, maximum_strict }` (`crates/ai/src/plan.rs:114-119`) with unit tests in the same file's `mod tests` (from `:715`; caps at `:887-906`); `ConstraintDisposition { Required, Prefer }` (`crates/tool/src/registry.rs:56-61`). `Registry::advertise` / `advertise_selected` (`registry.rs:3080,3089`) share `advertise_matching` (`:3101`), which orders by `advertisement_priority` (`:3120-3124`, core above extension) and spends the tool-count cap (`:3129-3137`) and the strict cap (`:3141-3153`) in that order; per-tool lowering is `lower` (`:3697-3806`).
- Typed degradation reasons: the registry emits `catalog.strict-schema-unsupported` (`registry.rs:3747`) and `catalog.grammar-unsupported` (`:3783`) as `Dropped` adjustments. The OpenAI codecs emit the same strict reason through `StrictFallbackReason::reason_id` (`crates/ai/src/codec/schema.rs:25-30`) at `openai_chat.rs:1452,1665` and `openai_responses.rs:2848,3150`; the `openai_chat.rs:4607` and `openai_responses.rs:5116-5143` hits are test assertions.
- Proved in `crates/tool/tests/contracts.rs` (2026-10-22, `omp2` at `1cc90158cc`; the tests still exist at `73f19cff4c`: `advertisement_spends_capacity_by_priority_and_receipts_strict_exhaustion` `:620`, `out_of_subset_schema_never_lowers_strict` `:699`, `each_grammar_dialect_is_native_only_where_the_route_enforces_that_dialect` `:2485`, `on_unsupported_error_refuses_where_unspecified_would_drop` `:2546`, `on_unsupported_error_refuses_when_a_budget_would_drop_it` `:2607`): strict and tool-count budgets are spent in priority order across core and extension registrations with typed `Dropped` receipts; each grammar dialect (Lark, Regex, Ebnf) stays native only on a route that enforces that dialect and otherwise falls back to the plain JSON Schema as `catalog.grammar-unsupported`; `on_unsupported=Error` refuses instead of dropping for a non-strict route, an out-of-subset schema, an unsupported dialect, and a lost strict or tool-count budget.
- Resolved by the 2026-12-16 amendment below: the refusal in point 4 is a lowering-time error. Every `RegistryError::UnsupportedConstraint` is raised inside `lower` (`registry.rs:3718,3741,3774`) or by `budget_constraint_error` from `advertise_matching` (`:3134,3147`, helper `:3834`); no registration entry point (`register_*`, from `:2288`) raises it. The code is unchanged, the text now matches it.
- Codec emission (2026-10-23): the OpenAI Responses codec is the only one that emits a native grammar, and `custom_tool_grammars_preserve_exact_syntax_and_definition_on_wire` already pinned Regex, Lark, and Ebnf on its wire; the earlier "not checked" note missed it. Codecs with no grammar form reject a grammar tool with a typed capability error before the wire: GitLab (`workflow_codec_rejects_custom_tool_grammars`, Lark only; refusal `gitlab.rs:862-863`, test `:2201`) and Ollama (`tool_grammars_of_every_dialect_are_rejected_before_the_wire`, all three dialects, plus `strict_tool_schemas_are_rejected_and_loose_ones_encode`; refusals `ollama.rs:424-430`, tests `:1081,1095`). The Responses wire test is `openai_responses.rs:5528` (grammar emission `:2856`). Schema-only transports read `ToolInputConstraint::wire_schema()` (`crates/ai/src/call.rs:828`), which returns the non-strict fallback for every dialect (`every_grammar_dialect_degrades_to_its_non_strict_fallback_on_schema_only_transports`, `call.rs:1752`).
- Request bodies (2026-10-23), each pinned by `a_grammar_tool_lowers_to_its_non_strict_fallback_schema` in its codec module: OpenAI Chat sends `{"type":"function","function":{"name","parameters"}}` carrying the fallback and omits `strict` entirely; Bedrock Converse sends `toolConfig.tools[].toolSpec.inputSchema.json` carrying the fallback; Anthropic Messages sends it as a `ClientTool` with `strict` unset. Gemini refuses it instead, with `CapabilityMismatch` at the encoding phase and `RetryAction::Never` (`a_grammar_tool_is_refused_before_the_wire`, `gemini.rs:4274-4315`; guard `:1117`). Test sites: `openai_chat.rs:4892`, `bedrock.rs:2673`, `anthropic.rs:3842`.
- Resolved (2026-10-24, owner): a grammar tool's fallback ships verbatim on Anthropic. `normalize_tool_schema` gained a `close_objects` flag (`crates/ai/src/codec/anthropic.rs:835`, applied at `:884`); `plan_tool_schemas` (`:1128-1138`) passes `tool.input.grammar().is_none()`, i.e. `false` for grammar fallbacks, so their deliberately loose shape is preserved while every ordinary tool schema keeps the Anthropic-wide `additionalProperties: false` closing. Pinned by `a_grammar_tool_lowers_to_its_non_strict_fallback_schema`, which now asserts the open, verbatim fallback.
- End-to-end proof across Lark, Regex and Ebnf (2026-12-15, `crates/tool/tests/grammar_dialects_e2e.rs`, offline): each dialect is registered as a real tool, lowered by `Registry::advertise` for the gateway and for each embedded catalog route, then encoded by the real codecs. Asserted outcomes: OpenAI Responses sends the grammar natively in its own syntax and definition; OpenAI Chat and Anthropic Messages send the non-strict fallback with no grammar text and no strict claim; Ollama and Gemini refuse with `CapabilityMismatch` before the wire. A route that enforces only two dialects drops the third with a `catalog.grammar-unsupported` receipt, and `on_unsupported = Error` refuses it naming the dialect. Passed on BuildBuddy (`just remote remote-plain-test omp-tool`, 115 of 115).
- Still not checked against the providers this row names: no codec is exercised against a live provider here, and the registry normally lowers a grammar to its fallback before these codecs see it on a route that cannot enforce the dialect, so these codec paths remain a second line of defence rather than the primary one.
- **Live check 2026-12-24 (not a pass).** One request was sent to `https://api.x.ai/v1/responses` with the model `grok-3-mini`, using the xAI API key the owner named (read from the keychain; the key was not printed and was not stored in the repository). The tool was the native grammar form this record pins for OpenAI Responses: `{"type":"custom","format":{"type":"grammar","syntax":"regex","definition":"^(yes|no)$"}}`. The endpoint answered 422: `tools[0].type: unknown variant custom, expected one of function, web_search, x_search, image_...`. So this xAI route does not accept that grammar wire.
- A second request with an ordinary `function` tool, sent to confirm the key and the endpoint, was refused with 403 `permission-denied`: the team has no credits or licenses. One retry got the same refusal. No live acceptance or fallback was observed, and no other provider was tried.
- Drift since the previous seal: `crates/tool/src/registry.rs`, `crates/tool/tests/contracts.rs` and `crates/ai/src/codec/anthropic.rs` changed after `698f2bb784` (2026-12-02). Read at `73f19cff4c`, none of those changes touches constraint lowering, `advertise`, the dialect or budget logic, or the grammar fallback. They add `LeafReplacementRegistry::fence`, a typed `RegistryError::VerdictShape { name, source }` (with `a_verdict_shape_error_names_its_cause`), `list_only` and `projects_stream_match_text` on tools, and an `is_system_notice` guard in Anthropic's `append_message` so async notices keep their own wire message.

## Amendment (2026-12-16): point 4 is a lowering-time refusal

Source: the closeout plan's gap 0021-G3 (`docs/research/adr-partials-closeout-plan.md`), whose recommendation is to amend the text, not the code, and the council review of 2026-12-16 under the owner's 2026-12-14 delegation. This is a council decision, not a fresh owner ruling. It was read against the source at `73f19cff4c`; no code changes.

Decision text point 4 is replaced by:

4. An intent that can never be satisfied on a route (`on_unsupported=ERROR` where the route lacks the capability or dialect, the schema is outside the strict subset, or the strict-schema or tool-count budget is exhausted) is refused with a typed `RegistryError::UnsupportedConstraint` when `Registry::advertise` lowers the tool for that route. It is never dropped silently and never left to fail on the wire.

Why lowering time, not registration: capability and budget belong to a route, and the route is user-controlled (Context point 2), so a registration cannot know them. A declaration-time check could only reject on facts it does not have.

Consequences: a refusal surfaces when a route is lowered, not when the extension registers, and the same registration can lower on one route and be refused on another. Points 1 to 3 are unchanged.

## References

- The Harness Playbook, "The inference" — "Strict sampling needs budgets and dialects"
- pi `packages/ai/src/utils/schema/CONSTRAINTS.md` (the pass-through approach)
- 0016, 0017, 0018, 0020, 0022
- `crates/ai/src/plan.rs`, `crates/ai/src/call.rs`, `crates/tool/src/registry.rs`,
  `docs/py/13-inference.md`
