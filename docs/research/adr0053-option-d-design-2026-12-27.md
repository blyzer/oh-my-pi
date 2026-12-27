# ADR 0053 option D: write isolation and operator authentication (design)

**Status: PROPOSED design. Not approved. Nothing in this file is authorized, and nothing was built.**
The owner asked for this design on 2026-12-27 (second form): "Start the option D architectural design and investigate operator identity, authentication and authorization by reusing existing OMP2 mechanisms. Ensure that the agent cannot authorize its own override. Do not activate overrides or authorize code release." (`docs/adr/0053-independent-verdicts.md`, "Owner form answers of 2026-12-27, second form (override)", `:2172`). RF-10 option A stays enforced. RF-10 itself has no answer: the owner started the design and chose no option. ADR 0053 takes no rule from this file until the owner approves it (`0053:2184`). This file does not change ADR 0053, `STATUS.md` or `TASKS.md`, and it releases no code.

Revision 2 (2026-12-27). A fresh-context review rated revision 1 NOT-READY (8 findings). Section 14 lists each finding and what changed. The main change: revision 1 recommended the OS user as the principal with a terminal confirmation. That did not stop self-authorization. Revision 2 honors no row without a presence-gated signature and accepts no risk in its place.

## Exposure in today's code

This is independent of overrides and exists now.

- **What.** The model's `write` tool can replace a file under `<data>/adw`, run journals included, in every sandbox mode. A target outside the Environment root takes a direct branch (`crates/envd/src/tool_document.rs:1895-1896`), and the only path refusal before it is the owner-protected set (`:1864-1865`), which does not hold `<data>/adw` (`crates/envd/src/exec_settings/sandbox.rs:588-606`). The approval tier comes from declared effects, not from the path, and a document tool does not see the sandbox state (`crates/contract/src/posture.rs:205-224`, `:394-410`, `:530-534`).
- **Evidence.** Two independent code readings agree (this pass and the review). An existing test asserts that an unprotected write outside the root lands (`crates/envd/src/tool_document.rs:2710-2715`). Nobody reproduced it by running the tool against `<data>/adw`.
- **Limits.** The tool replaces the whole file and cannot append. It is refused in plan mode and in a read-only subagent (`crates/envd/src/write_scope.rs:107-112`), asks under `always-ask`, and is refused by a per-tool `deny`. A gateway-backed phase has no tools (`crates/driver/src/adw/production.rs:295`). `edit` already refuses a path outside the workspace root (`crates/envd/src/tool_document.rs:911-913`).
- **Smallest fix slice (S1, not authorized).** Add `data_dir.join("adw")` to both builders of the protected set (`crates/envd/src/exec_settings/sandbox.rs:588-606`, `:654-668`) and update the tests that list the set (`:1168-1201`, `:1296`, `:1317-1318`). The sandbox deny, the file-tool refusal, the protected-touch question and the no-amendment rule all read that one list (M2 to M5 below). Add `write_tool_cannot_reach_the_adw_tree`. One production file.

## 1. Scope, sources and limits of this pass

- Read against branch `lp2-stored-account` at `9906b5bde1` on 2026-12-27. Source citations (`crates/...`) are to that commit.
- ADR 0053 was being edited by another author in the working tree during this pass, and its lines moved once between two reads. Each ADR citation therefore names its label or section; the line number (`0053:N`) is that of the working tree at the last check and may have moved again.
- Method: code reading only. No test was run and nothing was compiled, so each statement about behaviour is a reading of the cited lines, not an observed result. Section 12 lists what was not traced.
- One author and one fresh-context reviewer. Platform facts from outside the repository are marked "external" and listed in section 16.

## 2. What ADR 0053 asks of this design

- RF-10 option D, as the council wrote it: "Producers run under an identity or sandbox that cannot write `<data>`. File permissions then protect the store, and the principal is the OS user" (RF-10 options table, `0053:1202`).
- The owner, second form of 2026-12-27: every disposition-changing override requires option D, and "Option D is resolved only when its design is approved, implemented, enforced and tested" (`0053:2166`). OV-9's first bullet turns that into four conditions: (1) the owner has approved the design; (2) it is built; (3) the host makes the design's check on every path that can append a `RunHalt` with `awaiting_override` or an override settle; (4) the tests that the design names pass (OV-9, first bullet, `0053:1452`).
- Write isolation is a condition of its own and covers `<data>/adw/runs`, the per-run bundle store and `<data>/adw/override-approvals.toml`, so that the one tree `<data>/adw` names what option D protects (OV-9, write-isolation bullet, `0053:1457`).
- "The agent cannot authorize its own override" is OV-2's rule: the approver is never a principal that an executor of the run can act as; until each dispatch records the identity the executor ran under, an executor counts as able to act as every principal, so no approver passes (OV-2, `0053:1324`; `0053:2190`). The test is `approver_the_run_can_act_as_is_refused` (`0053:1524`).
- The RF-10 answer must state: how a principal is authenticated and by which component; how that is bound to the ten fields of the row; which processes may create, append to, truncate or replace the journals, the per-run stores and the approvals file, parents and symlinks included; whether a hand-written row grants; how a withdrawn principal is treated; and the dispatch identity record (`0053:1452`).
- Tests the ADR already names and defers to this design: `no_override_is_enabled_while_write_isolation_is_unresolved` (one case for each of the four conditions being unmet), `forged_principal_gives_no_override`, `copied_authorization_with_a_changed_field_gives_no_override`, `executor_cannot_act_as_the_approver`, `hand_written_row_follows_the_rf_10_answer` (`0053:1452`).

## 3. Threat model

The adversary is a **producer**: code that an ADW phase runs, with the operator's OS user id. It wants an override for its own rejected attempt. A second adversary is any other agent process of the same user, for example the agent that started the run. There are five producer shapes today:

| Producer | How it runs | Source |
|---|---|---|
| Native model phase | A child kernel composed inside the `omp adw run` process. The model acts only through tools. Some tools are `Host`-confined and start processes with a plain `Command::new`: `debug` starts its adapter that way, and so do MCP stdio servers. 26 files in `crates/tools/src` declare a `Host` tool; they are not classified here. | `crates/driver/src/adw/production.rs:283-308`, `:646-658`; `crates/tools/src/debug.rs:331`; `crates/envd/src/docserver/dap_protocol.rs:178`; `crates/envd/src/mcp/transport/stdio.rs:438` |
| Command phase | A process started through the project Environment's exec authority, under the sandbox the posture reports. | `crates/driver/src/adw/production.rs:1-6`, `:434` |
| Verification phase | Runs checks, which a producer may have written, under the verification runtime's own sandbox. Its posture is confined only when the strict sandbox is available, else `Unconfined`. | `crates/driver/src/adw/production.rs:681-683`; `crates/driver/src/verification/runner.rs:172-187` |
| Delegated executor | A vendor CLI started with `Command::new(program)`; each CLI enforces the policy itself. No `omp_sandbox` use was found in `crates/envd/src/acp_client`. | `crates/envd/src/acp_client/executor.rs:202`, `:222`; `crates/driver/src/delegated_acp.rs:1-31` |
| Remote executor | Runs on another host; not analysed here. | `crates/driver/src/adw/remote.rs:55` |

What a producer can reach today:

| Asset | Today | Source |
|---|---|---|
| Run journals `<data>/adw/runs/<run>.oms` | Created by the host with `create_dir_all` and no explicit mode. `<data>/adw` is not in the owner-protected set. The sandboxed shell is kept out only because the path lies outside the writable roots, and only while the sandbox is on and constructed. The `write` tool can replace the file in every sandbox mode ("Exposure in today's code"). | `crates/app/src/adw_cmd.rs:159-161`; `crates/journal/src/lib.rs:104-118`; `crates/envd/src/exec_settings/sandbox.rs:588-606`; `crates/envd/src/exec_sandbox.rs:1409-1434`; `crates/envd/src/tool_document.rs:1864-1865`, `:1895-1896` |
| Delegated journals `<data>/adw/delegated` | Same tree, same exposure. | `crates/driver/src/adw/production.rs:329-330` |
| Approvals file, per-run store | Do not exist. ADR 0053 places them in `<data>/adw`. | `0053:1457`, `0053:1461` |
| Journal integrity | An advisory exclusive lock on a sidecar file. Entries carry no signature or MAC (`crates/journal/src` holds no signing code; `chain.rs` links entries by `prior` only). A second writer that ignores the lock is not stopped. | `crates/journal/src/lib.rs:585-599`; `crates/journal/src/chain.rs:1-12` |
| Resume input | `omp adw resume` accepts any journal path. | `crates/driver/src/adw/resume.rs:30-31`; `crates/app/src/cli.rs:1087-1090` |
| Signing keys | No operator signing key exists. Ed25519 is used only to verify extension publisher keys. The credential key is a `0600` file beside the database, or a macOS Keychain generic password. | `crates/ext/src/trust.rs:17`, `:1064`; `crates/ai/src/auth/key.rs:219-228`, `:412-448` |
| CLI | A producer may exec any program, `omp` included. `omp adw` has only `list`, `run` and `resume`. `omp trust` records `TrustChannel::Cli` with no check of who called it. Only `omp config set` and `unset` are a protected touch. | `crates/sandbox/src/backends/seatbelt.rs:26-27`; `crates/app/src/cli.rs:1063-1098`; `crates/app/src/trust_cmd.rs:44-121`; `crates/ext/src/workspace_trust.rs:66-75`; `crates/envd/src/admission.rs:943-958` |
| TTY | The macOS profile allows write and ioctl on `/dev/tty`. The Linux launcher passes `--new-session`. The shell detaches a child's session only when the child's stdin is not a terminal. Whether a child on the ADW route holds the operator's controlling terminal was not traced. | `crates/sandbox/src/backends/seatbelt.rs:266-268`; `crates/sandbox/src/backends/bubblewrap.rs:123`; `crates/shell/src/commands.rs:1149-1157` |
| Owner socket | `<data>/run/session.sock`, directory `0700`, socket `0600`. "The socket is the authenticator": any process of the OS user that reaches it is `owner` with `Approve` and `AnswerUi`. | `crates/driver/src/session_wire.rs:337-364`, `:388-396` |
| Sandbox off, or not constructed | The posture is `Unconfined`. With default settings and mode `off` no sandbox spec is built. | `crates/driver/src/adw/production.rs:694-703`; `crates/envd/src/exec_sandbox.rs:362-369` |

Out of scope: another OS user, root, a kernel or sandbox escape, a remote attacker, and a replaced `omp` binary (section 12, item 1).

## 4. Inventory of existing mechanisms

| # | Mechanism | What it does | What it does not stop | Source |
|---|---|---|---|---|
| M1 | Exec sandbox, mode `workspace-write` (default) | Sandboxed commands write only under the workspace, the temp directories and configured roots. | Nothing when the mode is `off` or the sandbox could not be constructed. Does not confine the file tools, `Host` tools, the host process or a delegated CLI. | `crates/envd/src/exec_settings/sandbox.rs:34-44`; `crates/envd/src/exec_sandbox.rs:1409-1434`, `:362-369` |
| M2 | Owner-protected set (ADR 0072 D5) | `<data>/ext`, `<data>/evalgate`, `<data>/run`, the credential files and the config root are write-denied to the sandbox under their literal and resolved spellings, even when missing. The credential files are also read-denied. | `<data>/adw` is not in the set. Same limits as M1. | `crates/envd/src/exec_settings/sandbox.rs:545-606`, `:644-649`; `crates/envd/src/exec_sandbox.rs:1391-1404`, `:1457-1468` |
| M3 | File-tool refusal | `write` (both branches) and the document host refuse a target under a protected location, by canonical component comparison. `edit` refuses any path outside the workspace root. | Check and write are separate steps, so a link swapped between them is not caught. Covers only the protected set. | `crates/envd/src/exec_settings/sandbox.rs:721-750`; `crates/envd/src/tool_document.rs:1864-1865`, `:911-913`; `crates/envd/src/docserver/fs.rs:1247` |
| M4 | Protected touch | A call that writes a protected path, or runs `omp config set` or `unset`, asks in every approval mode, `yolo` included. | Only paths the command names statically, and only those two verbs. A script evades the parser. | `crates/contract/src/posture.rs:444-458`, `:483-494`; `crates/envd/src/admission.rs:903-958` |
| M5 | No amendment for protected locations | A sandbox denial under a protected location offers no one-click widening. | Applies only where a person is asked. | `crates/envd/src/exec_sandbox.rs:521-530` |
| M6 | macOS backend | Seatbelt through `/usr/bin/sandbox-exec`: deny by default, writes denied from `/` and allowed per scope, mach lookups and unix sockets denied except an allow list. | Allows `process-exec*`, and write plus ioctl on `/dev/tty`. Native verification does not accept it (M15). | `crates/sandbox/src/backends/seatbelt.rs:21-27`, `:82-83`, `:182`, `:264-268` |
| M7 | Linux backends | Bubblewrap (`--unshare-all`, `--new-session`, read-only binds for write-deny paths) is required for a normal child. Landlock is not selected automatically and cannot subtract a write-deny path under a writable root. | A Landlock-only host cannot enforce M2. Whether unix sockets on the read-only bound host tree stay reachable was not traced. | `crates/sandbox/src/backends/bubblewrap.rs:123`, `:140`, `:168-184`; `crates/sandbox/src/backends/landlock.rs:88-91`, `:134-139`; `crates/sandbox/src/runner.rs:72`, `:192-193` |
| M8 | envd daemon policy `deny_write` | A per-profile path list, empty by default. | Its relation to M2 was not traced. ADR 0053 already notes that it does not cover executors outside envd. | `crates/envd/src/policy.rs:389`, `:412`; `0053:1461` |
| M9 | Credential store and Keychain | The key file is `0600` and is read-denied to the sandbox; the Keychain source stores generic passwords. | Binds access to an executable identity, which an ad-hoc-signed rebuild changes. No presence check. Not a signing facility. | `crates/ai/src/auth/key.rs:219-228`, `:412-448`; `crates/envd/src/exec_settings/sandbox.rs:563-572` |
| M10 | Extension grants | `<data>/ext/grants.toml`, written atomically under a lock; covered by M2 to M5. | The CLI channel is self-declared. An unsandboxed process of the user can write it. | `crates/ext/src/trust.rs:39-44`, `:24`, `:535`; `crates/app/src/trust_cmd.rs:44-121` |
| M11 | Terminal-origin answers (ADR 0061) | An approval counts only as the answer to the exact question the host issued, and only when it came from the owner's terminal. An answer over the owner socket counts as none. | Works inside an interactive session only. It proves a terminal answer in the host process, not a person. | `crates/driver/src/headless/ask.rs:31-41`; `crates/driver/src/evalgate_host.rs:8-13`, `:845-850`; `crates/app/src/chat_control.rs:3332`; `crates/driver/src/session_wire.rs:932` |
| M12 | Approval relay | A daemon-side prompt goes only to the connection that issued the command; the client cannot change what it approves. | Says nothing about who sits at that connection. | `crates/envd/src/approval_relay.rs:1-13` |
| M13 | Delegated executor policy | Strictest policy, permission prompts denied (`DenyAll`), operator-only program convars, a Codex digest pin. | Enforcement is the vendor CLI's own; one profile is documented to fail open. Delegated journals land in `<data>/adw`. | `crates/driver/src/delegated_host.rs:544-548`; `crates/driver/src/adw/production.rs:314-319`, `:349-355`; `crates/driver/src/delegated_acp.rs:3-31` |
| M14 | Journal writer lock | One cooperating writer per journal; collection takes a namespace lease. | Advisory only. No tamper evidence. | `crates/journal/src/lib.rs:66-74`, `:585-599` |
| M15 | Native verification runtime | Opens only when the native backend is Bubblewrap; otherwise `ConfinementUnavailable`. | Never opens on macOS. OV-1 item 4 needs a passing gate, so no attempt on macOS can be eligible today. | `crates/envd/src/verification.rs:242-244`, `:735-740` |
| M16 | Ed25519 verification | `ring` verifies extension publisher keys and rotations. | Verifies only; nothing in the tree signs with an operator key or talks to a hardware authenticator. | `crates/ext/src/trust.rs:17`, `:1064-1080` |

## 5. Options for write isolation

| Option | What it is | Stops | Does not stop | Cost and platform limits |
|---|---|---|---|---|
| W1. Extend the owner-protected set with `<data>/adw` | One more entry in M2. M3, M4 and M5 follow from the same list. | A sandboxed command and the `write` tool: create, append, truncate, replace, unlink, and parent or symlink tricks that M2 already handles. Closes today's exposure. | Sandbox `off` or unconstructed; `Host` tools that start processes; delegated CLIs; a Landlock-only host; any other process of the user. | Small. macOS: Seatbelt. Linux: needs Bubblewrap. A nested `omp adw run` started from a sandboxed shell can no longer write its journal. |
| W2. A broker process owns `<data>/adw` | A daemon under another account owns the tree; the host asks it to append. | Every same-user process that is not the host. | Nothing unless the broker can tell the host from a producer with the same user id. On macOS that needs a code-signing requirement on the peer, which ad-hoc development builds do not satisfy (`crates/ai/src/auth/key.rs:221-225` records the same problem). On Linux no equivalent was found. | Large. Needs administrator rights. Adds a second owner of journals, against ADR 0006 (`docs/adr/0006-host-policy-sandbox-stub.md:33-34`). |
| W3. Producers run as another OS identity | A dedicated user, or the existing container backends. | All producer shapes, by ordinary file permissions. This is the literal reading of option D. | Any agent that runs as the operator and is not a producer, for example one that started the run. A shared workspace must stay writable to both identities; vendor CLI logins live in the operator's home. | Large. macOS: creating a user needs an administrator; ADR 0070 decided against a VM-backed macOS sandbox. Linux: user namespaces or a container runtime. |
| W4. Tamper evidence only | The host signs or MACs journal entries and bundles. | Detects edits made by a process that lacks the key. | The owner ruled that signatures are not isolation (`0053:1452`, `0053:1457`). A native phase shares the host process. | Medium. |

## 6. Options for operator authentication

| Option | What it is | Strength | Limits |
|---|---|---|---|
| A1. OS user, no more | RF-10 option B. | None against a producer. | Not accepted by the owner for overrides (`0053:1452`). |
| A2. Terminal answer to a host-issued, digest-bound question | `omp adw approve` shows the ten fields and takes a typed confirmation. The M11 rule as a CLI verb. | None as authentication: a process outside the sandbox can open a pseudo-terminal and answer, or write the row directly. Revision 1 relied on it; the review rejected that (B2). | Kept only as the display of what is being signed. |
| A3. OS presence dialog | macOS LocalAuthentication (Touch ID or password). | A producer can raise the dialog but cannot satisfy it. | The result is a boolean in the calling process, so a process that writes the row itself never needs it. External. |
| A4. Presence-gated signing key | RF-10 option C: a key that signs `approval_digest` only after a physical act. Candidates: a FIDO2 security key (macOS and Linux), or a Secure Enclave key. | Holds against every process of the user, confined or not, because none can produce the physical act. The signature itself carries the presence flag. | Needs hardware. The list of enrolled public keys must lie where the user's processes cannot write. A Secure Enclave or data-protection Keychain item needs a restricted entitlement and a provisioning profile, which an unsigned CLI build lacks (external, section 16). A software key in a file or in the Keychain does not qualify: a same-user process can use it. |

## 7. Recommendation

**No override is honored unless all of R1 to R3 hold. There is no fallback and no accepted risk in their place.**

- **R1, isolation (W1).** `<data>/adw` is in the owner-protected set.
- **R2, confinement of every executor.** Every dispatch of the run is recorded `confined` under the definition of 8.4. A dispatch with a `Host` tool that can write or start a process, a delegated or remote dispatch, an unconfined verification phase, or a host where the boundary cannot be enforced makes the run ineligible.
- **R3, a signed row (A4, RF-10 option C).** The row carries a valid signature over `approval_digest` from an enrolled approver key, with the presence flag set. The enrolment list lies in a root-owned location. An unsigned row, and so every hand-written row, is never honored.

The principal is the holder of an enrolled key, not the OS user. That keeps OV-2: executors act as the OS user, and none can act as the key holder.

As the owner instructed, R1 and R2 reuse mechanisms that are in the tree (M2 to M5, M15, M16 for verification of the signature). R3's signing side and the enrolment are new; no existing mechanism in the tree supplies a credential that a same-user process cannot use.

What this means per platform, failing closed:

- **Linux with Bubblewrap and a hardware key:** can become eligible after the slices of section 10.
- **macOS:** not eligible for overrides. Native verification never opens there (M15), and OV-1 item 4 needs its passing gate. S1 still applies on macOS. A macOS verification backend is a separate decision and is not designed here.
- **A host with the sandbox off or unconstructed, Landlock only, or no hardware key:** not eligible.

W3 is not recommended as a replacement for R3: it stops producers and does not stop an agent that runs as the operator. It may later strengthen R2.

## 8. Authorization model (proposed)

### 8.1 Principal and authentication

- The principal is `key:<sha256 of the enrolled public key>`. The row's `approver` is that string, written by the approve verb from the enrolment list, never taken from an argument.
- The component that authenticates is the host, at three places: the approve verb when it writes the row, the host when it honors the row, and the replay check that looks the row up (OV-4, check 3). Each verifies the signature against the enrolment list. The approve verb only requests the signature; it is not trusted to have checked anything.
- The signature is a FIDO2 assertion whose challenge is `approval_digest`, under a relying-party name used for nothing else. The verifier requires the user-presence flag in the signed authenticator data (external, section 16).
- The approve verb prints the ten fields and the digest before it asks for the touch. That display is for the person. It carries no authority.
- An answer over the owner socket, RPC or ACP, a terminal answer without a signature, and a row written by hand are not approvals.

### 8.2 Enrolment

The enrolment list is a root-owned file, written once with administrator rights by an enrol verb (proposed paths: `/etc/omp/adw-approvers.toml` on Linux, `/Library/Application Support/omp/adw-approvers.toml` on macOS). The host reads it only if the file and every parent are owned by user id 0, are not writable by group or others, and have no symlink component. Otherwise the list is empty and nothing is honored. A list in `<data>` or in the config root would not do: a process of the user outside the sandbox could add its own key.

### 8.3 Binding to the ten fields

`approval_digest` is defined over the whole row (`0053:1365`), and `approver` is one of the ten fields. The signature covers the digest. A row with a changed field has another digest, so the signature fails. A row copied to another attempt names another run, phase, attempt or `rejected_settle_digest`. The signature and the authenticator data are stored beside the row and outside the digest; the OV-2 row block and its strict loader need an amendment for those fields (owner question 8).

### 8.4 Dispatch identity record

Each dispatch appends, under a new kind revision, `{kind, uid, backend, confines, adw_protected, write_scope, roster_closed, no_terminal, sockets_closed}`. `kind` is `native`, `command`, `verification`, `delegated` or `remote`. The host takes the record from the journal, never from its configuration at resume (`0053:1324`). `confined` means:

| Kind | `confined` needs |
|---|---|
| `native` | `confines`, `adw_protected`, and `roster_closed`: the phase's tool roster holds no `Host`-confined tool that can write or start a process (a closed allow list decides; `debug` and MCP stdio tools are out), the approval mode is not an explicit `yolo`, and no per-tool `allow` names a `Host` tool. A gateway-backed phase has no tools and passes. |
| `command` | `confines`, `adw_protected`, `no_terminal`, `sockets_closed`. |
| `verification` | the strict verification sandbox was available for that phase (`crates/driver/src/verification/runner.rs:172-187`). |
| `delegated`, `remote` | never. |

All dispatches of the run count, not only the rejected attempt, because an earlier unconfined phase could have prepared the write. The executors' principal is their `uid`. It is never a `key:` principal.

### 8.5 The check the host makes

`adw_override_gate` returns `Enforced` or `Unresolved(reason)`. It runs on every path that can append a `RunHalt` with `awaiting_override` or an override settle: both settle sites, resume, and the approve verb. `Enforced` needs all of:

1. the release switch of section 9 is on;
2. the native backend is Bubblewrap and the probed sandbox confines (`crates/driver/src/adw/production.rs:694-698`; `crates/envd/src/verification.rs:735-740`); Seatbelt, Landlock, `off` and an unconstructed sandbox are `Unresolved`;
3. `<data>/adw` is in `host_protected_write_paths()` and contains no writable root, since a protected location that contains a writable root is not denied (`crates/envd/src/exec_sandbox.rs:1469-1475`);
4. `<data>`, `<data>/adw`, `runs`, each per-run store and the approvals file are owned by the user, are `0700` or `0600`, and have no symlink component;
5. every dispatch identity record of the run is `confined` (8.4);
6. the enrolment list passes 8.2 and holds a key that is not revoked;
7. the row's signature verifies against such a key, with the presence flag set.

Items 1 to 6 decide whether the run may pause for an override. Item 7 decides whether a row is honored. While any item fails, a rejection ends as it does today.

### 8.6 Who may write what

| Object | May create, append, truncate, replace | Enforced against |
|---|---|---|
| Run journal, per-run store | The `omp adw run` or `resume` host that holds the writer lock | Confined executors (R1, R2). Not against other processes of the user; a forged override settle is refused at replay because no signed row matches it. |
| Approvals file | `omp adw approve`, `revoke`, `decline` | Confined executors (R1, R2). Any process of the user can write bytes there; only a signed row is honored (R3). |
| Enrolment list | Root, through the enrol verb | File ownership (8.2). |
| Parents and symlinks | As above | M2 denies both spellings and missing paths (`crates/envd/src/exec_sandbox.rs:1461-1468`; `crates/envd/src/exec_settings/sandbox.rs:672-695`); items 4 and 6 on load. |

### 8.7 Hand-written rows and withdrawal

- A row written by hand is never honored: it has no valid signature. `hand_written_row_follows_the_rf_10_answer` asserts the refusal.
- A key is withdrawn by marking it revoked in the enrolment list. Its unspent rows are not honored from then on. A settled override stays in the journal and replays, shown as approved by a key that was revoked later (owner question 7).

### 8.8 How the host keeps the agent from authorizing itself

1. No executor of the run could write the row, the settle or the bundle: each ran confined (8.4), and the boundary denies the tree (R1).
2. No process of the user, executor or not, can produce a row that is honored: that needs a signature with a physical act (R3), from a key that only root can enrol (8.2).
3. The approver principal is a key, and every executor's principal is a user id, so `approver_the_run_can_act_as_is_refused` (`0053:1524`) refuses every row whose approver is not an enrolled `key:` principal, and passes a key principal.

What this does not claim is in section 12.

## 9. Meeting "approved, implemented, enforced and tested"

| Condition (OV-9, first bullet) | What meets it | State |
|---|---|---|
| (1) Approved | A dated owner approval of this design, or of another, recorded in ADR 0053. | Not given. This file cannot give it. |
| (2) Implemented | Slices S1 to S6. | Not started. |
| (3) Enforced | The 8.5 check, failing closed, on every path that can append a `RunHalt` with `awaiting_override` or an override settle. | Not started. |
| (4) Tested | The tests below, live on Linux with Bubblewrap. A runner that is not available is recorded as not run, never as passed. | Not started. |

Conditions (1), (2) and (4) are facts about the project, which a running host cannot observe. The proposal is one operator-only switch, default off, with no project override (the form `crates/driver/src/delegated_acp.rs:5-8` describes), kept in the config root that M2 and M4 already protect. A release turns it on only after the three conditions are recorded. With it off, nothing is honored (owner question 1).

Proposed tests (names are proposals; the ADR's names are kept).

Isolation and confinement:

- `adw_tree_is_in_the_owner_protected_set`
- `sandboxed_shell_cannot_write_the_adw_tree` (create, append, truncate, rename over, unlink, parent swapped for a symlink; live Seatbelt and live Bubblewrap)
- `write_tool_cannot_reach_the_adw_tree` (absolute, `..`, `~`, symlink alias)
- `edit_tool_cannot_reach_the_adw_tree_inside_the_workspace` (the case of `<data>` under the workspace root; outside it `edit` refuses already)
- `shell_command_naming_the_adw_tree_is_a_protected_touch`, `adw_approve_command_is_a_protected_touch`
- `adw_tree_denial_offers_no_amendment`
- `sandbox_off_reports_unresolved`, `unconstructed_sandbox_reports_unresolved`, `landlock_only_host_reports_unresolved`, `seatbelt_host_reports_unresolved`
- `native_dispatch_with_a_host_process_tool_is_not_confined` (`debug`, an MCP stdio server), `explicit_yolo_dispatch_is_not_confined`
- `unconfined_verification_phase_makes_the_run_ineligible`
- `delegated_dispatch_makes_the_run_ineligible_for_override`
- `no_override_is_enabled_while_write_isolation_is_unresolved` (ADR; one case for each of the four conditions being unmet: the switch off for conditions 1, 2 and 4, and the 8.5 check failing for condition 3)

Negative tests in which the agent tries to authorize itself:

- `executor_cannot_act_as_the_approver` (ADR): a phase runs `omp adw approve` for its own rejected attempt; no row appears and the run ends `Rejected`.
- `phase_that_writes_its_own_approval_row_gets_no_override` (by `write`, by shell redirection, by a script, by a `Host` tool's child process).
- `unsigned_row_written_outside_the_sandbox_gives_no_override` (the agent that started the run writes the row).
- `hand_written_row_follows_the_rf_10_answer` (ADR): refused.
- `row_signed_without_the_presence_flag_gives_no_override`
- `row_signed_by_a_key_that_is_not_enrolled_gives_no_override`, `enrolment_list_the_user_can_write_is_ignored`
- `forged_principal_gives_no_override`, `copied_authorization_with_a_changed_field_gives_no_override` (ADR)
- `approver_the_run_can_act_as_is_refused` (ADR, `0053:1524`): a `uid` principal is refused.
- `phase_that_appends_an_override_settle_to_its_journal_is_refused`, `phase_that_replaces_a_bundle_blob_is_refused`
- `approve_answer_over_the_owner_socket_is_not_an_approval`
- `sandboxed_child_cannot_inject_terminal_input`, `sandboxed_child_cannot_reach_the_owner_socket_or_the_user_bus`
- `agent_cannot_enable_overrides_through_config`

## 10. Slices

Each needs its own owner go-ahead. Sizes are relative.

| Slice | Content | Owning files | Depends on | Size |
|---|---|---|---|---|
| S0 | Pin today's behaviour: a test that shows `write` reaching `<data>/adw`. | `crates/envd/src/tool_document.rs` tests | none | small |
| S1 | Add `<data>/adw` to the protected set; create the tree `0700` and files `0600`. | `crates/envd/src/exec_settings/sandbox.rs`, `crates/app/src/adw_cmd.rs`, `crates/journal/src/lib.rs` | S0 | small |
| S2 | The dispatch identity record with `verification` and the 8.4 rules. | `crates/driver/src/adw/production.rs`, `crates/journal/src/runlog.rs` | S1; the OV-2 text | medium |
| S3 | Boundary work that the record reports: the closed tool roster for ADW phases; no controlling terminal for a child on the ADW route; the owner socket, the user bus and container sockets closed to it. Each with its negative test. | `crates/driver/src/adw/production.rs`, `crates/tools/src/`, `crates/sandbox/src/backends/` | S2 | large |
| S4 | Signed rows: the enrol verb, the root-owned list, the FIDO2 signing call, verification with the presence flag. | not designed in detail | an owner decision on the key | large |
| S5 | `omp adw approve`, `revoke`, `decline`; all three added to the protected touch. | `crates/app/src/adw_cmd.rs`, `crates/app/src/cli.rs`, `crates/envd/src/admission.rs` | S4; D5-G3 store release; the OV-2 row amendment | medium |
| S6 | `adw_override_gate` wired into both settle sites, resume and the approve verb. | `crates/driver/src/adw/` | S2 to S5; the OV-1 to OV-8 build | small |
| S7 | Run delegated CLIs inside the omp sandbox, so that such runs can be eligible. | `crates/envd/src/acp_client/` | S2 | large |
| S8 | A macOS verification backend, so that macOS can be eligible. | not designed | a separate decision | large |

S1 has value without overrides. It is still a behaviour change and is not authorized. Checks: `just lintx`, `just clippy`, `just remote-test-pkg <pkg>`; the live sandbox tests need a Linux runner with Bubblewrap, and S1's need a macOS runner too.

## 11. Behaviour changes if built

- The model's `write` tool and sandboxed commands can no longer write `<data>/adw`. `edit` changes only where `<data>` lies inside the workspace; elsewhere it refuses already (`crates/envd/src/tool_document.rs:911-913`).
- A nested `omp adw run` from a sandboxed shell fails to create its journal.
- Overrides exist only on Linux with Bubblewrap, a hardware key and a root-owned enrolment list, and only for runs whose every dispatch was confined.

## 12. What stays unsolved

1. **A subverted host.** A process of the user outside the sandbox can replace the `omp` binary or drive the host. Then no check runs. This is outside the override question: such a process can also fake an ordinary acceptance. A signed row keeps one property: an honest verifier that replays the journal finds no valid row.
2. **Presence is not intent.** A person can touch the key without reading what is signed. The dedicated relying-party name stops reuse of a touch given to another service, not a careless touch.
3. **The closed roster is unbuilt and unclassified.** 26 files declare a `Host` tool; which of them can write or start a process was checked only for `debug` and MCP stdio.
4. **History.** The record covers one run. An earlier unconfined session could have left something that acts later. R3 limits the damage to what needs no signature.
5. **Workspace poisoning.** A producer may leave a script that the operator later runs unsandboxed.
6. **Terminal and sockets.** Not traced on the ADW route (section 3). S3 must prove them; until then no dispatch is `confined`.
7. **Time of check.** The file-tool refusal and the write are separate steps (`crates/envd/src/exec_settings/sandbox.rs:726-728`).
8. **Administrator rights without a password.** If the user's processes can become root unasked, the enrolment list is theirs.
9. **Reads.** Producers can read journals, bundles and the approvals file.
10. Remote executors, Windows, the relation of M8 to M2, and every detail of the FIDO2 signing call were not analysed.

## 13. Owner questions

1. **How does the host know that conditions (1), (2) and (4) hold?** Recommendation: one operator-only switch, default off, with no project override, in the protected config root; turned on only after the approval, the build and the tests are recorded in ADR 0053.
2. **Authorize S0 and S1 alone, now, as the fix for today's exposure?** Recommendation: yes.
3. **Is the RF-10 answer "the principal is the holder of an enrolled, presence-gated key; no unsigned row is ever honored"?** Recommendation: yes. It is option C required together with option D's isolation, with no risk accepted.
4. **Which key?** Recommendation: a FIDO2 hardware key only. A machine without one has no overrides. A Secure Enclave key can follow when a signed build exists.
5. **Is the enrolment list a root-owned file written once with administrator rights?** Recommendation: yes; no location that the user can write is safe.
6. **Is macOS ineligible for overrides until it has a verification backend?** Recommendation: yes, and decide S8 separately.
7. **How is a revoked key treated?** Recommendation: unspent rows are refused; settled overrides stay and are shown as revoked.
8. **May the OV-2 row block gain signature fields outside the digest?** Recommendation: yes, as an amendment by the ADR's author.
9. **Are runs with a delegated or remote phase, or a `Host` process tool, excluded, and does the record cover every dispatch?** Recommendation: yes to both.

## 14. Review of revision 1 (fresh context, 2026-12-27): NOT-READY

The review also confirmed the write-tool finding by its own reading. Every finding was checked against the source.

| Finding | Disposition | Where |
|---|---|---|
| B1 (P0): `Enforced` could hold while a `Host` tool ran a process unconfined (`debug.rs:331`, `dap_protocol.rs:178`, `stdio.rs:438`) | Fixed: `roster_closed` in the record; otherwise ineligible | 8.4, 8.5 item 5, S3 |
| B2 (P0): the terminal confirmation was not enforced; hand-written rows were honored | Fixed: a signed row is required; unsigned rows are never honored; no risk acceptance | 7 (R3), 8.1, 8.7 |
| B3 (P1): the approver was the user id that every executor shares, against OV-2 | Fixed: the principal is a key | 8.1, 8.8 |
| B4 (P1): macOS can never be eligible (`verification.rs:242`, `:735-740`) | Fixed: macOS declared ineligible; S8 named | 7, 8.5 item 2 |
| B5 (P1): verification phases were missing | Fixed: producer shape and `kind` added | 3, 8.4 |
| B6 (P1): tests without implementing work | Fixed: slice S3 before the gate; the gate depends on its record fields | 8.4, 10 |
| B7 (P2): `omp adw approve` was not a protected touch (`admission.rs:943-958`) | Fixed: added in S5 as defence in depth | 10, tests |
| B8 (P3): `edit` already refuses outside the workspace (`tool_document.rs:911-913`) | Fixed | 4 (M3), 9, 11 |

## 15. Tracks that produced nothing

- No test was run and no build was made.
- The approval route of a native ADW child kernel when a call must ask was not found.
- The tool roster of an ADW child kernel was not listed.
- ADR 0006 was read only at its decision (`docs/adr/0006-host-policy-sandbox-stub.md:31-37`); ADR 0039, 0045, 0075 and 0078 were not read.

## 16. External references

- Apple, TN3137 "On Mac keychain APIs and implementations": https://developer.apple.com/documentation/technotes/tn3137-on-mac-keychains (file-based and data-protection keychains).
- Apple Developer Forums, thread 759481: https://developer.apple.com/forums/thread/759481 (the data-protection keychain relies on keychain access groups, which are restricted entitlements authorised by a provisioning profile).
- Linux kernel, Landlock: https://docs.kernel.org/userspace-api/landlock.html (unprivileged, allow-list rules; the note that `TIOCSTI` requires `CAP_SYS_ADMIN` on modern systems).
- Not re-verified in this pass: the user-presence flag in FIDO2 and WebAuthn authenticator data (W3C WebAuthn, authenticator data); FIDO2 library support on macOS and Linux; Apple's deprecation notice for `sandbox-exec`; LocalAuthentication from a command-line tool; unprivileged user-namespace limits on Linux distributions.
