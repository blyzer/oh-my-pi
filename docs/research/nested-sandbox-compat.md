# A compatibility profile for programs that bring their own sandbox

Evaluated 2026-12-28; nothing here is built. Owner decision it answers: "Evaluate a separately authorized nested-sandbox compatibility profile without weakening the default security guarantees."

**Owner decision of 2026-12-28, after this evaluation:** the Landlock guard against named pipes is "always on where the kernel supports it. Container tools don't work inside the sandbox." There is no setting. So a profile could only help programs that make namespaces and mount nothing, such as browsers; for `bwrap` and Podman it is off the table on kernels with the guard.

## The problem

Beside a path the user denied inside a subdirectory (`packages/app/.env`), omp holds the directories above it with mounts the command does not see, so that `git mv` and other renames work. A program with a user namespace of its own could leave those mounts behind and move the directory out of the rule. So omp refuses such namespaces there, and `unshare`, `bwrap`, rootless Podman and Chromium's sandbox fail. The session explains it and names the path.

Mounts are a second, separate obstacle. Where the kernel has Landlock ABI 2 or later (Linux 5.19, with Landlock on), every command runs in a Landlock domain, and the kernel refuses all mounts in one. So `bwrap`, Podman and `unshare --mount` fail there under every rule, with or without a nested denied path. A user namespace alone still works without such a path.

## Recommendation

For programs that need namespaces but no mounts, which means browsers: **offer one rerun of the command with visible pins.** The same directories become ordinary mounts in the command's view. These hold in a namespace of the program's own too, so the protection is the same, and the price is convenience, not safety. The profile must never drop the pins.

| | default (hidden pins) | rerun (visible pins) |
|---|---|---|
| denied file unreadable, its directories unmovable | yes | yes |
| user namespaces | refused | allowed |
| mounts, so container tools | refused | refused (Landlock ABI 2 or later) |
| renames and hard links across those directories | work | fail with `EXDEV`; `mv` copies |
| kernel code a command can reach | less | as in any workspace without a nested denied path |

The last row is all that is given up for safety: user namespaces open more of the kernel to a hostile program. Every omp session without a nested denied path accepts that today.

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
- Before the Landlock guard, and still on kernels without it: where namespaces are allowed, `unshare` with user, mount, PID and network namespaces works, and so does a nested `bwrap`. With the guard both fail at their first mount (`live_bubblewrap_a_nested_sandbox_cannot_mount_under_the_guard`). A nested `bwrap --unshare-all` failed to find its loopback device while omp's network was off; with `--share-net` it ran. The profile would not change that.

Tried by hand in a throwaway VM (Debian 13, official Node 24 image, kernel 6.18), with the guard and without it:

- Chromium 156, headless, with its own sandbox on, renders a page with the network enabled, with the guard as without. With the network scoped (the default) or disabled it does not start, with the guard or without: the seccomp filter refuses the Unix sockets it opens. So for Chromium the profile would also need the network enabled. The namespaces it makes are also a test (`live_bubblewrap_the_namespaces_of_a_browser_work_under_the_guard`).
- Podman 5.4 did not work in omp's sandbox before the guard either when the user has subordinate IDs, which is the usual setup: `newuidmap` is setuid and `no_new_privs` disarms it. Without such IDs and with the network enabled it ran, and with the guard it fails at its first mount.

## Size

Small: one more kind of approval, a flag in the sandbox spec that selects visible pins (the code path exists for older Bubblewrap versions), and live tests for prompt, rerun and protection.
