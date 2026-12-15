# scripts/exec-image

Remote execution image for `omp adw` (ADR 0040, Part G).

## What is baked in

The image carries every dependency that `just test-pkg omp-envd` needs, because
remote actions run with networking disabled (`REMOTE_POSTURE.network = Disabled`
in `crates/driver/src/exec_composer.rs`).

| Layer | Contents |
|-------|----------|
| System packages | `build-essential`, `cmake`, `ninja-build`, `pkg-config`, `ca-certificates`, `git`, `python3`, `curl`, `zstd`, `rsync` |
| Rust tooling | `rustup toolchain install` of the channel and components in `rust-toolchain.toml`; `just`; `cargo-nextest 0.9.146` (prebuilt). The toolchain must be in the image because the remote action has no network |
| buf | `buf` 1.73.0 (`buf-Linux-x86_64` release asset), checksum-verified against the sha256 pinned in `.github/workflows/ci.yml`; `just lint` and `just fmt-check` run it over `crates/proto` |
| uv | Used by `fetch-python.sh` to install pure-Python bundled packages |
| CPython bundle | `fetch-python.sh /opt/omp-python` — `python-build-standalone` archive at `TAG=20260807 VER=3.14.7`; sets `PYO3_CONFIG_FILE=/opt/omp-python/python/pyo3-config.txt` |

**cmake and ninja** are required because `.cargo/config.toml` sets
`CMAKE_GENERATOR = "Ninja"`, and `audiopus_sys` builds vendored Opus via the
`cmake` crate when no system `libopus` is found by `pkg-config`.

**The CPython bundle cannot be fetched at run time.** It must be in the image.

## Drift guard

`scripts/exec-image/check-pkg-drift.sh` verifies that every package installed
by `apt-get install` in the Dockerfile is also present in the
`apt-get install -y` call in `scripts/remote-verify-runner.sh`, and vice versa.
Run it after editing either file:

```
scripts/exec-image/check-pkg-drift.sh
```

It exits non-zero and lists the offending packages on failure.

## Build, pin and publish

Run this when `rust-toolchain.toml`, the `fetch-python.sh` `TAG`/`VER`, or the nextest or buf pin changes.
The build context MUST be the repository root: the CPython layer copies `crates/py`.
The builder must be able to read that tree: Apple `container` sends an empty context for a worktree under
`/private/tmp` (the `crates/py` layer then fails with `fetch-python.sh: not found`). Build from a copy under `$HOME`.

```sh
# 1. Build (from the repository root; linux/amd64, which is what the runner executes)
docker build --platform linux/amd64 -f scripts/exec-image/Dockerfile \
  -t ghcr.io/blyzer/omp-reapi:candidate .

# 2. Push, then read the registry digest of what was pushed
docker push ghcr.io/blyzer/omp-reapi:candidate
docker buildx imagetools inspect ghcr.io/blyzer/omp-reapi:candidate | sed -n 's/^Digest: *//p'
```

Pin it in the operator's `~/.o2/config.cfg` (never a project file; remote placement is
operator-controlled):

```
sv_exec_remote_image docker://ghcr.io/blyzer/omp-reapi@sha256:594261301b292693d05d8eff36bd03a27cd3463acb85bacd4433aee2b616796f
```

## Running the G1 omp-envd measurement

With the image pinned, in an operator config that also sets
`sv_exec_remote_endpoint` (`grpcs://remote.buildbuddy.io`),
`sv_exec_remote_credential env:BUILDBUDDY_API_KEY`, and the former BuildBuddy
profile facts as operator data
(`sv_exec_remote_credential_header x-buildbuddy-api-key`,
`sv_exec_remote_arch_spelling short`,
`sv_exec_remote_fixed_properties workload-isolation-type=oci`,
`sv_exec_remote_refuse_action_cache true`), and a workflow whose phase is
`command = ["just", "test-pkg", "omp-envd"]`:

```sh
omp adw run <workflow> --exec-policy remote-only --max-attempts 1
```

Record wall time, client CPU and peak memory (`scripts/measure-recipe.py`) in
`docs/audits/remote-verification-trial.md`.

## Verified 2026-10-24

- The Dockerfile builds. First build ever, on an Apple-silicon host with Apple's
  `container` CLI (`container build --arch amd64 -f scripts/exec-image/Dockerfile
  -t ghcr.io/blyzer/omp-reapi:candidate .`, 15.6 minutes), including
  `fetch-python.sh` inside the build. Pushed as
  `ghcr.io/blyzer/omp-reapi@sha256:772594c52a49c67ba4545f8ce8a1de30a592300afd97e08a28975dc143ca0cc0`
  (tag `candidate`). The first push attempt failed at the last blob with a ghcr
  `BLOB_UPLOAD_UNKNOWN` 404; an immediate retry succeeded.
- The image unblocks the `omp-envd` recipe: `audiopus_sys` builds (cmake is
  present) and the whole suite compiles and runs remotely through the omp REAPI
  backend. The run record is in `docs/audits/remote-verification-trial.md`,
  including the process-lifecycle tests that fail nondeterministically inside
  the remote sandbox.

## Not verified

- The previously published image (`2026-10-16-path`) already carried
  `/usr/local/rustup/toolchains/nightly-2026-08-08-x86_64-unknown-linux-gnu`, so it was built some
  other way and that recipe is not in the repository.

## Verified 2026-12-15 (buf 1.73.0 pin)

- `buf` 1.73.0 (`buf-Linux-x86_64`) is baked in. The build fails on a checksum mismatch against the sha256 that `.github/workflows/ci.yml` pins.
- Built with Apple `container` 1.4.1 (`container build --arch amd64 -f scripts/exec-image/Dockerfile -t ghcr.io/blyzer/omp-reapi:buf-1.73.0-20261215 .`) from a copy of the worktree under `$HOME`. Pushed; the digest was read back from `ghcr.io/v2/blyzer/omp-reapi/manifests/buf-1.73.0-20261215`:
  `ghcr.io/blyzer/omp-reapi@sha256:594261301b292693d05d8eff36bd03a27cd3463acb85bacd4433aee2b616796f`
  The index holds one `linux/amd64` manifest (`sha256:4fc68aceaf1b…`). `scripts/remote-verify.sh` pins this digest.
- Inside the image (`container run --rm --arch amd64`): `buf 1.73.0`, `just 1.59.0`, `cargo-nextest 0.9.146`, `python3` 3.11.2, `git` 2.39.5, `uv`, `cmake`, `ninja`, `rsync`, `zstd`, `curl`. The pinned `nightly-2026-08-08` has `rustfmt`, `clippy`, `rust-analyzer` and `rustc-codegen-cranelift`, auto-selected from `rust-toolchain.toml` with no network. `PYO3_CONFIG_FILE` points at an existing file.
- Not in the image: `cargo-deny` and `bwrap`. `remote-license-check` (justfile) and `remote-live-bubblewrap` install them when missing, which needs network.
- Not verified: a `remote-verify.sh` run on this image. The BuildBuddy runner script assumes the non-root `buildbuddy` user and `$HOME/.cargo`; the image has no `USER` directive and installs under `/usr/local/cargo` and `/usr/local/rustup`. A new image also changes BuildBuddy's snapshot key, so the next run is cold until a snapshot is seeded with `--seed`.
