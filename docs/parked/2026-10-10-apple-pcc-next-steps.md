# Apple PCC next steps

Status: closed. Discarded by the owner 2026-12-20 (context window far below 100K; a replacement connects as an OpenAI-compatible provider). Nothing here is pending. The text below is kept as history.
Source report: `docs/research/apple-pcc-integration.md` (see its "2026-12-16 research update")
Proposed ADR: `docs/adr/0042-apple-pcc-integration.md`

GitHub Issues are disabled for `blyzer/oh-my-pi`; these tasks use the repository's parked-work handoff convention.

## Dependencies

```text
PCC-1 access request
  -> PCC-2 signed host proof
  -> PCC-3 CLI/distribution eligibility decision
  -> PCC-4 applefm PCC ABI extension
       -> PCC-5 catalog/capability/quota/error integration
            -> PCC-6 macOS integration tests
                 -> PCC-7 documentation / release gate
```

## Tasks

### PCC-1 — Obtain managed PCC access

- **Objective:** Verify whether the project account can receive Apple's managed PCC entitlement.
- **Scope:** App Store Small Business Program status, first-time download threshold, capability request, account assignment.
- **Owner:** project owner / Apple Developer account.
- **Acceptance:** entitlement assignment or a documented denial/blocker with Apple's response.
- **Blocker:** external Apple account access; no code should be written before this is known.
- **2026-12-16:** Apple still lists the same three conditions (App Store Small Business Program, under 2 million first-time downloads, entitlement assigned to the account). The request goes through `https://developer.apple.com/contact/request/private-cloud-compute/`, which needs an Apple ID sign-in. Desk research cannot close this task; only Apple's response can.

### PCC-2 — Signed macOS PCC proof host

- **Objective:** Prove the current FoundationModels SDK can construct `PrivateCloudComputeLanguageModel` in a signed macOS host.
- **Scope:** minimal host only; availability, reason, quota usage, context size, one text response, streaming, cancellation.
- **Target:** separate scratch proof host; do not add it to the OMP runtime yet.
- **Acceptance:** reproducible signed run log and entitlement/device/OS matrix.
- **Depends on:** PCC-1.

### PCC-3 — CLI and distribution eligibility

- **Objective:** Establish whether an independently distributed OMP CLI can invoke PCC.
- **Scope:** compare ad hoc/TestFlight/App Store signed host behavior with direct CLI behavior; record whether iCloud login is required or whether entitlement/account state is sufficient.
- **Acceptance:** explicit allowed/blocked result; no inference from on-device availability.
- **Depends on:** PCC-2.
- **2026-12-16:** no Apple primary source read mentions Developer ID, notarization or command-line tools for PCC, so this is still unknown. Ask Apple the question in step 2 below in parallel with PCC-1, so the answer does not wait for the proof host. Do not infer an answer from the third-party "Mac App Store only" claims; they cite no Apple text.

### PCC-4 — Extend `omp-ai::local::applefm` backend

- **Objective:** Add PCC as an explicit backend beside `SystemLanguageModel` without changing on-device behavior.
- **Scope:** dynamic symbols, backend selection, availability evidence, context size, locale, quota and typed errors; preserve Linux stub.
- **Acceptance:** macOS build and unit ABI tests; Linux build remains framework-free.
- **Depends on:** PCC-3.

### PCC-5 — Catalog and runtime semantics

- **Objective:** Register an explicit PCC route and map capabilities conservatively.
- **Scope:** provider/route identity, no silent fallback, quota exhaustion, cancellation, retry policy, receipts and observability.
- **Acceptance:** provider selection and failure states are explicit in catalog/runtime tests.
- **Depends on:** PCC-4.

### PCC-6 — Streaming/tool/structured-output validation

- **Objective:** verify capabilities instead of inheriting on-device assumptions.
- **Scope:** streaming, multi-turn continuity, tool conformance, guided generation, cancellation and concurrent request behavior.
- **Acceptance:** each capability is classified supported/restricted/unsupported/unknown with a macOS test or documented Apple limitation.
- **Depends on:** PCC-4 and PCC-5.

### PCC-7 — Documentation and release gate

- **Objective:** document setup, entitlements, supported OS/device/region, quota, privacy/provider switching and troubleshooting.
- **Acceptance:** docs list the external blocker and PCC implementation status; release checklist refuses PCC claims without entitlement proof.
- **Depends on:** PCC-1 through PCC-6.

## Explicit non-goals

- No OpenAI-compatible HTTP gateway unless PCC-3 proves direct invocation impossible and a signed companion host is justified.
- No iCloud credential flow unless Apple's documented PCC path requires it.
- No change to existing on-device Apple behavior.
- No PCC implementation in OMP before PCC-3 closes.

## Next steps as of 2026-12-16 (owner action)

Owner ruling 2026-12-16: 0042 needs more research and stays parked. The research is done as far as public Apple text goes (findings, URLs and dates are in the research update); what remains needs the owner's Apple Developer account. Nothing below authorizes a production change.

1. **Check the account.** Confirm which Apple Developer Program account OMP would sign with, whether it is enrolled in the App Store Small Business Program, and its first-time download count. Apple's page states the criteria, but the Small Business Program's own eligibility rules (`https://developer.apple.com/app-store/small-business-program/`) were not read in this research; read them, since the criteria say "App Store" throughout and OMP may have no App Store app.
2. **Submit the request and ask Apple the deciding questions.** Sign in and use `https://developer.apple.com/contact/request/private-cloud-compute/`. In the request, or in a follow-up through Developer Support or the Developer Forums, ask in writing:
   - Can a Developer ID signed, notarized, directly distributed macOS app hold `com.apple.developer.private-cloud-compute`?
   - Can a command-line tool (alone, or embedded in or launched by a signed app bundle) use it, and does it need a provisioning profile?
   - What does "ad hoc distribution" cover on macOS, and may an account with no App Store app be granted the entitlement?
   - What is the daily request limit, is there a per-minute or concurrency limit, and what are the planned fee and its start date?
   - What happens with no signed-in iCloud account (SSH, headless)?
3. **Record Apple's answer verbatim** in this file and in the research note: entitlement granted or denied, the stated reason, and the answers to step 2. That closes PCC-1 and gives PCC-3 its Apple-side half.
4. **Provide a signed proof host (B2).** A Mac on macOS 27 or later with Apple Intelligence enabled and an iCloud account signed in, plus an Xcode that ships the 27 SDK (the exact version is not confirmed from Apple's pages). This starts PCC-2 only after the entitlement is assigned.
5. **Decide on the outcome.**
   - If Apple allows Developer ID or CLI use: PCC-2 and PCC-3 proceed as written above.
   - If Apple allows App Store apps only: decide whether OMP accepts an App Store companion host (the ADR's Alternatives D and E, currently rejected, and against this file's non-goals) or closes 0042 as not viable. That is an owner decision and needs a new dated amendment to ADR 0042.
   - If Apple does not answer: leave 0042 parked; do not write PCC code.
6. **Watch for the fee.** If Apple publishes pricing or per-developer limits, add them to the research update and re-check whether the free tier still fits an open-source CLI.

Re-check trigger: Apple's reply, or a change in the Apple pages listed in the research update (access page, entitlement page, `PrivateCloudComputeLanguageModel` page). Until then, no further research round is useful.
