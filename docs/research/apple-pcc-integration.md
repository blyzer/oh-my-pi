# Apple PCC Integration Research — OMP v1.x and OMP²

Status: superseded. Discarded by the owner 2026-12-20 (context window far below 100K; a replacement connects as an OpenAI-compatible provider). The research below is kept as history.
Date: 2026-10-10

## Executive conclusion

Apple PCC is technically aligned with OMP²'s existing Apple Foundation Models boundary, not a new HTTP provider ecosystem. Apple documents `PrivateCloudComputeLanguageModel` as another `LanguageModel` consumed by the same `LanguageModelSession` API. The smallest technical extension is therefore a second Apple backend behind `omp-ai::local::applefm`, sharing request/session/streaming/error machinery while selecting on-device or PCC explicitly.

A hard feasibility blocker remains: Apple requires a managed PCC entitlement assigned to an eligible Apple Developer account and describes use through App Store, TestFlight, or ad hoc distributed apps. A directly distributed OMP CLI may not be eligible. This must be proven with a signed macOS sample before product work.

Recommendation: extend the existing Apple provider boundary (Alternative B), with explicit `on-device` and `pcc` backend modes. Do not silently fall back between them. Do not add a Swift HTTP gateway unless the signed-process proof shows a direct CLI cannot consume PCC.

## OMP² baseline

Source: `crates/ai/src/local/applefm.rs` at OMP² `dec59c1287567e788f4fc331e381b62ccaa0c9d0` / current `omp2` lineage.

Execution path:

```text
catalog/provider route
  -> AppleFmTransport
  -> AppleFm::availability / stream
  -> dynamic FoundationModels.framework ABI
  -> SystemLanguageModel.default
  -> LanguageModelSession
  -> RawEvent / ChatEvent stream
```

Observed implementation facts:

- `crates/ai/src/local/applefm.rs` is the provider transport and codec seam.
- macOS loads `/System/Library/Frameworks/FoundationModels.framework/FoundationModels` dynamically.
- Non-macOS builds compile a typed unavailable stub; Linux does not link Apple frameworks.
- The native ABI resolves `SystemLanguageModel`, `LanguageModelSession`, generation options, availability and guardrail symbols.
- Availability distinguishes OS, architecture, framework, Apple Intelligence settings, model readiness and runtime failure.
- Streaming is incremental and cancellable through `AppleFmStream` and `CancellationToken`.
- A 30-second framework timeout is enforced.
- `AdmissionControl::new(1)` limits process-local concurrency to one request.
- Catalog discovery emits provider/route data with wire model `apple-intelligence`, chat-only operations, context limit 4096, and runtime availability evidence.
- Current request lowering rejects tools/tool results, reasoning settings, structured output and non-text content where the dynamic ABI cannot prove support.
- Tool support is explicitly classified as `RequiresCompiledSwiftToolConformance`; structured generation is `DynamicSchemaAbiUnverified`.
- Errors are typed into capability, cancellation, timeout, unavailable, context, guardrail, locale, rate-limit and runtime categories.

The checked OMP² tree contains no separate Swift gateway or HTTP Apple provider. No distinct OMP v1.x Apple implementation was found in the available repository trees; the v1.x side therefore remains an evidence gap rather than an assumed architecture.

## PCC API findings

Official sources:

- [PrivateCloudComputeLanguageModel](https://developer.apple.com/documentation/foundationmodels/privatecloudcomputelanguagemodel)
- [Accessing Private Cloud Compute](https://developer.apple.com/private-cloud-compute/)
- [LanguageModelSession](https://developer.apple.com/documentation/foundationmodels/languagemodelsession)

Apple documents:

- `PrivateCloudComputeLanguageModel()` as a `LanguageModel` implementation.
- The same `LanguageModelSession(model:)` construction used by Foundation Models.
- `availability`, `isAvailable`, `quotaUsage`, `contextSize`, `supportedLanguages` and `supportsLocale`.
- A PCC-specific error enum.
- Availability on iOS/iPadOS/macOS/Mac Catalyst/visionOS/watchOS 27.0+ in the current documentation.
- PCC access for eligible App Store Small Business Program developers with fewer than 2 million first-time App Store downloads and a managed entitlement assigned to the developer account.
- Eligible apps can use PCC where Apple Intelligence is available and can test through TestFlight or ad hoc distribution.

Capability matrix:

| Capability | Evidence | Classification |
|---|---|---|
| Text generation | `LanguageModelSession.respond` example | Officially supported |
| Streaming | Inherited Foundation Models session API; requires signed SDK proof | Supported by shared API, runtime proof required |
| Multi-turn session | Shared `LanguageModelSession` | Official API shape; runtime proof required |
| Tools | Shared `LanguageModel` protocol, but OMP's dynamic Rust ABI cannot synthesize arbitrary Swift `Tool` conformances | Unknown for OMP; do not assume |
| Structured output | PCC conforms to `LanguageModel`, but OMP dynamic ABI has no verified schema witness support | Unknown for OMP |
| Context | `contextSize` | Officially supported |
| Quota | `quotaUsage` | Officially supported |
| Locale | `supportedLanguages` / `supportsLocale` | Officially supported |
| Cancellation | Session async APIs; OMP already has cancellation boundary | Needs signed runtime proof |
| Concurrent requests | No safe OMP assumption; current Apple provider admits one | Unknown; preserve one until measured |
| Session persistence | `LanguageModelSession` retains native transcript; durable cross-process persistence not established | Unknown |
| Usage accounting | PCC exposes quota usage, but mapping to OMP receipts is unverified | Unknown |

The documentation does **not** establish that direct iCloud login is the PCC authentication mechanism. The visible requirements are developer-account entitlement, distribution eligibility, device/region availability and Apple Intelligence state. A signed CLI eligibility proof is mandatory.

## External repository assessment

| Project | Commit | Finding | Recommendation |
|---|---|---|---|
| `keejkre/maclab` | unavailable; GitHub URL returned 404 | Could not verify repository or implementation | Treat as unavailable evidence; do not rely on it |
| `dkyazzentwatwa/apple-code` | `29ef774dc44bbac977d1f3c0bd3b0322ed977191` | Has provider/config entries for `apple-pcc`, reasoning levels and status/fallback UX, but `ModelClient` currently returns `UnavailableModelClient` saying PCC requires an SDK with `PrivateCloudComputeLanguageModel` and account/device access | Useful for explicit provider UX; not proof of PCC execution |
| `john-rocky/PrivateFoundationModels` | `29e0939d21ebc11535f7a0b985c6211af5524299` | Provides a Swift-shaped `LanguageModel` abstraction and an OpenAI-compatible optional server, but its documented Apple backend is on-device Foundation Models; PCC support is not established | Useful abstraction/testing patterns only; gateway is not required for OMP |
| `rudrankriyam/FoundationModelsAgent` | `4bc5676bb25b78d691cbcca4b8c2f98d430eaba7` | Accepts any native `LanguageModel`, adds policy, budgets, checkpoints and observability; no need to replace OMP's agent loop | Reuse conceptual evidence/policy patterns, not the agent architecture |

The requested `keejkre/maclab` repository could not be fetched at the supplied URL, so its PCC status is unresolved.

## Alternatives

| Alternative | Score /10 | Decision |
|---|---:|---|
| A. Extend existing Apple provider directly | 8.8 | Preferred boundary if PCC symbols can be loaded safely |
| B. Extend native Apple integration layer | 9.2 | Recommended implementation shape; shares ABI/session/error machinery |
| C. Dedicated PCC provider | 6.4 | Avoids some branching but duplicates Apple-specific lifecycle and availability |
| D. Native Swift adapter/IPC | 5.8 | Only justified if direct dynamic ABI cannot satisfy managed entitlement/signing |
| E. OpenAI-compatible gateway | 3.9 | Adds process, serialization, security and lifecycle cost; no technical need shown |
| F. Shared v1/v2 native component | 4.7 | v1 implementation is not present/evidenced; independent release/runtime constraints make code sharing premature |
| G. PCC through a future provider-neutral native backend | 7.5 | Viable if Apple changes ABI, but currently less direct than extending `applefm` |

Hard blocker overrides scores: if an independently distributed CLI cannot obtain the managed entitlement, direct OMP CLI PCC support must not be implemented as if it were available.

## Recommended design

```text
omp-catalog
  apple provider
    apple-intelligence / on-device route
    apple-pcc / PCC route (availability-gated)
          |
omp-ai::local::applefm
  AppleBackend::{OnDevice, PrivateCloud}
          |
  shared LanguageModelSession ABI, stream, cancellation, timeout,
  typed errors, quota/context evidence
```

- Preserve the existing `apple-intelligence` identifier and on-device behavior.
- Add PCC as an explicit route/provider identity only after entitlement proof.
- Never silently fall back PCC → on-device; privacy/capability/quota semantics differ.
- Keep Linux builds unchanged with a non-macOS unavailable stub.
- Extend availability evidence with PCC quota/context/eligibility state.
- Keep current one-request admission limit until concurrency is measured.
- Keep tool/structured-output capabilities disabled until compiled Swift conformance or ABI evidence exists.
- Map `quotaUsage` to typed OMP receipts only after observing its fields and reset semantics.

## Required proof of concept before implementation

1. Build a signed minimal macOS app/CLI host with the managed PCC entitlement.
2. Verify PCC availability and print its typed reason/quota/context evidence.
3. Run one text response.
4. Verify streaming and cancellation.
5. Verify multi-turn context.
6. Verify quota exhaustion and entitlement failure messages.
7. Test tools and structured output separately; absence is an explicit capability result.
8. Confirm whether an independently distributed CLI can run, or whether a signed companion app/host is required.

## Backlog tasks created

GitHub Issues are disabled for this repository, so the existing parked-work
convention is the task system. Actionable tasks and dependencies were written
to [`docs/parked/2026-10-10-apple-pcc-next-steps.md`](../parked/2026-10-10-apple-pcc-next-steps.md):

- `PCC-1`: request/verify the managed entitlement;
- `PCC-2`: signed macOS PCC proof host;
- `PCC-3`: CLI/distribution eligibility decision;
- `PCC-4`: extend `applefm` with a PCC backend;
- `PCC-5`: catalog/quota/error/runtime semantics;
- `PCC-6`: streaming/tool/structured-output validation;
- `PCC-7`: documentation and release gate.

`PCC-1` through `PCC-3` are external blockers. PCC implementation remains
unscheduled until `PCC-3` closes.

OMP v1.x remains an evidence gap: locate the production Apple provider source
or explicitly record that v1.x has no maintained Apple integration in this
repository.

## Current status

- Research: complete enough for a proposed architecture; external eligibility
  proof remains open.
- Architecture recommendation: proposed, pending signed-host/entitlement proof.
- Backlog update: completed in `docs/parked/2026-10-10-apple-pcc-next-steps.md`.
- PCC implementation started: **NO**.


## 2026-12-16 research update

Scope: re-check Apple primary sources for the five open questions (API and entitlement, direct distribution and CLI, how to request, OS/SDK, quota and pricing) and for changes since 2026-10-10. All pages were fetched on 2026-12-16. "Last-Modified" is the HTTP header Apple returned that day; it is a page-level date, not a statement of what changed. Doc pages were read through Apple's `developer.apple.com/tutorials/data/documentation/...json` mirror of the same DocC page.

**Result: the hard blocker is unchanged.** Apple still documents PCC for App Store apps with TestFlight and ad hoc testing. No Apple primary source says anything, either way, about Developer ID distribution or command-line tools. B1 (entitlement and CLI eligibility) and B2 (signed proof host) stay open. ADR 0042 stays parked.

### Confirmed by Apple primary sources

| # | Question | Finding | Source (Last-Modified) |
|---|---|---|---|
| 1 | API | `PrivateCloudComputeLanguageModel` is a variant of Apple Foundation Models that runs on PCC. It conforms to `LanguageModel`, so it is passed to `LanguageModelSession`. Members: `init()`, `isAvailable`, `availability` (`.available` / `.unavailable(_:)` with `UnavailableReason`), `quotaUsage`, `contextSize`, `supportedLanguages`, `supportsLocale(_:)`, and a nested `Error` enum (`quotaLimitReached`, `networkFailure`, `serviceUnavailable`). Apple says switching from the on-device model is a one-line change. | [PrivateCloudComputeLanguageModel](https://developer.apple.com/documentation/foundationmodels/privatecloudcomputelanguagemodel) (2026-11-20); [Error](https://developer.apple.com/documentation/foundationmodels/privatecloudcomputelanguagemodel/error) (2026-10-08); [Availability](https://developer.apple.com/documentation/foundationmodels/privatecloudcomputelanguagemodel/availability-swift.enum) (2026-11-20) |
| 1 | Entitlement | `com.apple.developer.private-cloud-compute`, a Boolean, default `NO`, "indicates whether the app can use Private Cloud Compute". It is a managed entitlement: Apple assigns it to the developer account. The page lists iOS, iPadOS, macOS, visionOS and watchOS 27.0+. It does not mention Developer ID, command-line tools, provisioning profiles or distribution channels. | [com.apple.developer.private-cloud-compute](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.developer.private-cloud-compute) (2026-10-08) |
| 2 | Who may use it | Three conditions, all required: enrolled in the App Store Small Business Program; fewer than 2 million first-time App Store downloads across all the developer's apps; the PCC entitlement assigned to the account. "Where Apple Intelligence is available, eligible developers can use PCC in their apps distributed on the App Store, and test PCC features via TestFlight or ad hoc distribution." Testing installs do not count as first-time downloads. If an app passes 2 million, or SBP enrollment ends, Apple notifies the developer, who must migrate to an alternative within 6 months. | [Accessing Private Cloud Compute](https://developer.apple.com/private-cloud-compute/) (2026-11-30) |
| 3 | How to request | The "Get the entitlement" button on the access page links to `https://developer.apple.com/contact/request/private-cloud-compute/`. That form needs an Apple ID sign-in, so its fields and any terms were not readable unauthenticated. The Foundation Models article and the class page both say to "request access to the managed entitlement" through that program page. | [Accessing Private Cloud Compute](https://developer.apple.com/private-cloud-compute/) (2026-11-30); [Adding server-side intelligence with Private Cloud Compute](https://developer.apple.com/documentation/foundationmodels/adding-server-side-intelligence-with-private-cloud-compute) (2026-12-03) |
| 4 | OS | `PrivateCloudComputeLanguageModel` and the entitlement are available from iOS, iPadOS, macOS, visionOS and watchOS 27.0 (Mac Catalyst 27.0 for the class). Apple tells apps to guard with an availability check and fall back to `SystemLanguageModel` on older systems. PCC needs a device that supports Apple Intelligence, region support, and a network connection. | class page and article above |
| 5 | Quota | A per-user daily request limit, counted against the user's iCloud account. Users can upgrade iCloud+ for a higher limit. No limit number is published. `QuotaUsage` exposes `isLimitReached`, `limitIncreaseSuggestion`, `status` and `resetDate`; Apple documents Xcode scheme options that simulate "approaching" and "reached". A quota can be reached while the model is still `available`. Exceeding the daily quota throws `quotaLimitReached`; Apple contrasts this with rate limiting and says the user waits for the reset or upgrades. | article (2026-12-03); [QuotaUsage](https://developer.apple.com/documentation/foundationmodels/privatecloudcomputelanguagemodel/quotausage-swift.struct) (2026-11-20); [WWDC26 session 319](https://developer.apple.com/videos/play/wwdc2026/319/) |
| 5 | Pricing | Eligible developers pay "no cloud API cost" and there are "no token costs to you, the developer". Footnote on the access page: daily limits "may vary by feature, request complexity, system demand, system policies, and other factors. Expanded access to such features will be available for a fee in the future." Use is subject to the Apple Intelligence Terms and Conditions. | access page; WWDC26 session 319 |
| 5 | Model limits | 32K-token context against 4-8K on-device; three reasoning levels (reasoning text counts against the context); no offline use; tools and guided generation carry over through `LanguageModelSession`. | article (2026-12-03); WWDC26 session 319 |

WWDC26 session 319, "Build with the new Apple Foundation Model on Private Cloud Compute", says PCC is integrated in the OS together with iCloud, needs "no account setup, no authentication and no API keys", and that requests are counted with the user's iCloud account. It does not discuss entitlement, distribution channel or command-line use.

Apple's note on restricted entitlements in daemons ([Signing a daemon with a restricted entitlement](https://developer.apple.com/documentation/xcode/signing-a-daemon-with-a-restricted-entitlement), 2026-10-08) says a standalone executable cannot embed a provisioning profile, so the supported route is an app-bundle target. It is about restricted entitlements in general and does not name PCC. It is background for B1, not evidence about PCC.

### Not established (unknown)

- Whether a Developer ID signed and notarized, directly distributed macOS app can hold the entitlement. Apple names App Store, TestFlight and ad hoc only. Silence in Apple's text is not permission.
- Whether a command-line tool, or a CLI wrapped in a signed app bundle or helper, can use PCC, and whether it needs a provisioning profile.
- What "ad hoc distribution" means for a macOS tool, and whether the account may use it outside an App Store app.
- Whether the entitlement is granted to an account with no App Store app, since the eligibility text is written for App Store apps and SBP members.
- The daily request limit, any per-minute rate limit, any concurrency limit, and the future fee schedule.
- Behavior when the host has no signed-in iCloud account, for example over SSH or headless. Apple says quota is tied to the user's iCloud account but does not describe the unsigned-in case.
- The contents and terms of the request form.
- Xcode and SDK version. Apple's pages read give OS 27.0 only. A search result points at the Xcode 27 release notes (`https://developer.apple.com/documentation/xcode-release-notes/xcode-27-release-notes`), which were not read.

### Secondary claims not relied on

Several search summaries, none from Apple, say the entitlement is "restricted to Mac App Store distribution" or is "profile-only" so that AMFI would refuse a Developer ID build. Those pages are aggregator or generated text with no Apple citation, and one says "Developer ID distribution is not mentioned anywhere", which matches what Apple's pages show. They are a prompt for the Apple question below, not evidence. Third-party sources also give macOS 27 "Golden Gate" a public release of 2026-09-14 (for example [9to5Mac release notes round-up](https://9to5mac.com/2026/09/09/macos-27-golden-gate-here-are-apples-full-release-notes/), not an Apple page); treat the release date as unconfirmed by Apple.

### What changed since 2026-10-10

- Eligibility wording is unchanged. A Wayback copy of the access page from 2026-09-26 ([archive](https://web.archive.org/web/20260926090040/https://developer.apple.com/private-cloud-compute/)) and one from 2026-11-01 ([archive](https://web.archive.org/web/20261101034629/https://developer.apple.com/private-cloud-compute/)) have the same three criteria and the same App Store, TestFlight and ad hoc sentence as the live page. The 2026-09-26 copy writes "two million first time" where the live page writes "2 million first-time"; that is wording, not a rule change.
- New since 2026-09-26: the access page carries a footnote that server-side Apple Intelligence features, including developer apps using PCC, are subject to daily usage limits and that "expanded access ... will be available for a fee in the future". It is present in the 2026-11-01 copy and absent on 2026-09-26. Wayback has no copy between those dates, so whether it landed before or after 2026-10-10 is unknown. Treat a future fee as announced, unpriced and unscheduled.
- Page-level modification dates: access page 2026-11-30; Foundation Models article 2026-12-03; `PrivateCloudComputeLanguageModel`, `Availability` and `QuotaUsage` pages 2026-11-20; entitlement and `Error` pages 2026-10-08. The article and class pages changed after 2026-10-10. The content read is consistent with the 2026-10-10 record. I did not hold a pre-2026-10-10 copy of those DocC pages, so I cannot say what text differs.
- New evidence, not a new rule: WWDC26 session 319 and the article state that quota is counted with the user's iCloud account. That answers part of the iCloud question in the original open items: the user's iCloud account carries the quota, while the developer is not asked for credentials. It also makes the headless and no-iCloud case a real unknown for a CLI.
- No Apple source read mentions Developer ID, notarization or command-line tools in connection with PCC. The CLI eligibility question is exactly as open as on 2026-10-10.

### Consequences for ADR 0042

- B1 and B2 are not cleared and cannot be cleared by further desk research. Apple's public text is silent on the deciding question, so only Apple's answer to the owner's account request, or a signed proof, can resolve it.
- The cost model is more constrained than the earlier note assumed. Usage is free to the developer today but is a per-user daily allowance with a stated future fee, so any OMP default that depends on PCC needs the quota and fee evidence in the capability record (Required gate 3).
- Nothing here changes the recommended design in this document. Alternative B stays the shape if Apple confirms eligibility.
- Owner ruling 2026-12-16: 0042 needs more research and stays parked. Actions are in [`docs/parked/2026-10-10-apple-pcc-next-steps.md`](../parked/2026-10-10-apple-pcc-next-steps.md).
