# 0042. Apple PCC extends the existing Apple Foundation Models boundary

Status: discarded by the owner on 2026-12-20; implementation was never started. The text below is kept as history.

> **Owner decision 2026-12-20: Apple PCC is discarded.** Its context window cannot get close to 100K tokens, which is not usable for agent work. A replacement model is connected as an ordinary OpenAI-compatible provider, through the existing `omp-ai` OpenAI-compatible path (`crates/ai/src/codec/openai.rs`, `crates/ai/src/call.rs`, `crates/ai/src/discovery/endpoints.rs`). This reverses the "Do not introduce an OpenAI-compatible gateway" line in the decision below, which was written for PCC. The on-device Apple Foundation Models route (`omp-ai::local::applefm`) is not part of this decision and is unchanged. The B1 entitlement and B2 signed-host blockers no longer apply.
Date: 2026-10-10
Area: inference/provider

## Decision proposed

If Apple confirms that an independently distributed OMP host can obtain and use the managed PCC entitlement, extend the existing `omp-ai::local::applefm` integration with an explicit PCC backend. Do not introduce an OpenAI-compatible gateway or a second agent loop.

```text
Apple catalog
  on-device route ─┐
                   ├─ omp-ai::local::applefm backend boundary
PCC route ─────────┘
```

The existing `apple-intelligence` on-device identifier and behavior remain unchanged. PCC selection is explicit; no silent PCC-to-local fallback is allowed.

## Evidence

- `crates/ai/src/local/applefm.rs` dynamically loads FoundationModels.framework and already owns availability, streaming, cancellation, timeout, concurrency and typed Apple errors.
- Apple documents `PrivateCloudComputeLanguageModel` as another `LanguageModel` consumed by `LanguageModelSession`.
- Apple documents PCC-specific availability, quota, context size, locale and error APIs.
- `apple-code` has an `apple-pcc` configuration lane but currently returns an unavailable-client explanation; it is not execution proof.
- `PrivateFoundationModels` and `FoundationModelsAgent` demonstrate reusable LanguageModel-shaped abstractions but do not establish OMP PCC access.
- The supplied `keejkre/maclab` repository URL was unavailable (404).

## Alternatives rejected for now

- Dedicated PCC provider: duplicates Apple lifecycle/availability and is less compatible with the existing boundary.
- Swift HTTP gateway: adds a process, serialization, security and deployment boundary without evidence that it is required.
- Sharing v1/v2 implementation code: v1 source was not located in the maintained OMP trees; share behavior/contracts first, not unverified ABI code.

## Hard blocker

Apple's current access page requires App Store Small Business Program eligibility, fewer than 2 million first-time App Store downloads, and a managed PCC entitlement assigned to the developer account. It describes App Store, TestFlight and ad hoc distribution. Direct CLI eligibility is not established.

## Required gates

1. Obtain/confirm PCC entitlement access.
2. Build a signed macOS proof host.
3. Verify availability, one response, streaming, cancellation, multi-turn context, quota exhaustion and entitlement failure.
4. Verify whether a directly distributed CLI is eligible.
5. Only then implement the dynamic PCC ABI and catalog route.

## Backlog dependency

```text
PCC access request
  -> signed host proof
  -> CLI/distribution eligibility decision
  -> applefm PCC ABI extension
  -> catalog/capability/error/quota integration
  -> macOS integration tests
  -> documentation
```

PCC implementation has not started.

## Owner questions

None open. The only gate is external: Apple must confirm that an independently distributed OMP host can obtain and use the managed PCC entitlement (Hard blocker; Required gates 1 and 2).

## Status in omp

**Status: Not started.** Blocked on two named prerequisites, neither cleared: (B1) the Apple PCC managed entitlement, including whether a directly distributed CLI is eligible for it; (B2) a signed macOS proof host.

- Re-checked 2026-12-16 against the tree: `crates/ai/src/local/applefm.rs` and `crates/ai/src/local/applefm/` hold the on-device boundary only. A case-insensitive search of `crates`, `extensions` and `fixtures` for `PrivateCloudCompute` finds nothing. No PCC backend, catalog route or test exists.
- Research record: `docs/research/apple-pcc-integration.md`.
- Implementation gate: none of the five Required gates is met, so no production change is authorized. At that time the record stayed `proposed`.

Parked 2026-12-16 pending owner action: owner ruling 2026-12-16 is that 0042 needs more research and stays parked; its status is unchanged (proposed, not started). The 2026-12-16 research update in `docs/research/apple-pcc-integration.md` re-read Apple's primary sources and found the blocker unchanged: Apple documents `PrivateCloudComputeLanguageModel` (macOS 27.0 and later) behind the managed entitlement `com.apple.developer.private-cloud-compute`, for App Store Small Business Program members under 2 million first-time downloads, in App Store apps with TestFlight and ad hoc testing, and says nothing about Developer ID distribution or command-line tools. Quota is a per-user daily limit counted against the user's iCloud account, with an unpublished number and a fee Apple says will come. This supersedes "Owner questions: None open" above, because the gate now needs the owner's Apple account. The owner must (1) confirm the Apple Developer account and App Store Small Business Program enrollment, (2) sign in and submit the request at `https://developer.apple.com/contact/request/private-cloud-compute/` and ask Apple in writing whether a Developer ID signed, directly distributed app or command-line tool can hold the entitlement, (3) record Apple's answer in `docs/parked/2026-10-10-apple-pcc-next-steps.md`, and (4) decide, if Apple allows App Store apps only, whether to accept an App Store companion host or close this record. No production change is authorized until then.

Audit 2026-12-26 (by reading code, not run): superseded by the owner decision of 2026-12-20 at the top of this record. It is discarded, so the pending owner actions, parking and B1/B2 gates above no longer apply. A search of `crates`, `extensions` and `fixtures` still finds no `PrivateCloudCompute` code.
