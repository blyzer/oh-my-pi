# A compatibility profile for programs that bring their own sandbox

Evaluated 2026-12-28; nothing here is built. Owner decision it answers: "Evaluate a separately authorized nested-sandbox compatibility profile without weakening the default security guarantees."

## The problem

Beside a path the user denied inside a subdirectory (`packages/app/.env`), omp holds the directories above it with mounts the command does not see, so that `git mv` and other renames work. A program with a user namespace of its own could leave those mounts behind and move the directory out of the rule. So omp refuses such namespaces there, and `unshare`, `bwrap`, rootless Podman and Chromium's sandbox fail. The session explains it and names the path. Without a nested denied path nothing changes; omp's own rules never cause it.

## Recommendation

**Offer one rerun of the command with visible pins.** The same directories become ordinary mounts in the command's view. These hold in a namespace of the program's own too, so the protection is the same, and the price is convenience, not safety. The profile must never drop the pins.

| | default (hidden pins) | rerun (visible pins) |
|---|---|---|
| denied file unreadable, its directories unmovable | yes | yes |
| user namespaces | refused | allowed |
| renames and hard links across those directories | work | fail with `EXDEV`; `mv` copies |
| kernel code a command can reach | less | as in any workspace without a nested denied path |

The last row is all that is given up: user namespaces open more of the kernel to a hostile program. Every omp session without a nested denied path accepts that today.

## Who authorizes it, and how it is shown

- The user, for one command, in the approval prompt that path and network refusals use. Never a setting of the project, never the model, and no "for the rest of the session" in a first version.
- Offered only after the command failed with the known message *and* the sandbox did refuse namespaces. The message alone is text a program can print, so it may raise the question and never answer it.
- The prompt says: "Run again and let this program create its own sandbox? The denied path stays protected. Renames across `packages/app` fail during this run."
- The result says that the command ran this way. Without a way to ask, nothing changes and the note stands.

## Could a helper avoid the loss?

- **A setuid helper** (`chrome-sandbox`): no. Bubblewrap sets `no_new_privs`, so setuid bits have no effect inside. Lifting that would weaken every session.
- **An outer broker** that starts the inner sandbox outside: Flatpak does this for Chromium with its portal and Zypak. It keeps namespaces closed, but needs a broker that builds sandboxes on request and a shim for each program. That is a large new trusted part to save one row of the table. Not recommended.
- **Running the program without its sandbox** (`--no-sandbox`): omp's sandbox stays, but the browser no longer confines web pages. This is the user's choice; omp must not suggest it as a fix.

## What was measured, and what was not

Measured in the Linux VM (ARM64, kernel 6.18, Bubblewrap 0.9), as an ordinary user:

- In a namespace of its own, a program could not unmount or bind its way past visible pins, nor uncover a denied file (`live_bubblewrap_default_rules_leave_user_namespaces`, `live_bubblewrap_a_denied_file_stays_covered_in_a_namespace_of_its_own`).
- Where namespaces are allowed, `unshare` with user, mount, PID and network namespaces works, and so does a nested `bwrap`. A nested `bwrap --unshare-all` failed to find its loopback device while omp's network was off; with `--share-net` it ran. The profile would not change that.

Not tested: Chromium and Podman themselves. Podman also needs `newuidmap`, a setuid program, so mapping more than one user will probably fail even in the rerun. Try both before building.

## Size

Small: one more kind of approval, a flag in the sandbox spec that selects visible pins (the code path exists for older Bubblewrap versions), and live tests for prompt, rerun and protection.
