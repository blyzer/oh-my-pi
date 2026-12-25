# Move the omp CI runner to a dedicated macOS user, then enable CI_LINUX_MODE=remote

Written 2026-11-15 against blyzer/oh-my-pi omp2 `bf873e3f53`. You run every command; nothing here was run by the agent.

## Why

- Today the runner `Envers-MacBook-Pro` is a LaunchAgent running as **you** (`~/Library/LaunchAgents/actions.runner.blyzer-oh-my-pi.Envers-MacBook-Pro.plist`, `UserName enverfrancisco`). Every job it runs can read your home, `~/.ssh`, `~/.o2`, `~/.omp` credentials and your keychain session.
- A LaunchAgent only runs while you are logged in. That is why the runner was offline after this morning's reboot. A LaunchDaemon with its own user starts at boot.
- `CI_LINUX_MODE=remote` sends 4 jobs to this Mac instead of `ubuntu-24.04`: `lintx_ratchet`, `runtime_spec`, `remote_linux`, `remote_seed` (`.github/workflows/ci.yml:53-58`, `:234`). They run the BuildBuddy path, which uses the `BUILDBUDDY_ORG_API_KEY` secret. Fork PRs always stay on `ubuntu-24.04` (`:234`). All other native jobs ignore the variable.

## Order (no downtime)

Register the new runner, stop (but do not unregister) the old one, prove the new one runs a job, then retire the old one. Both carry the labels `self-hosted, macOS, ARM64`, which is what `vars.MACOS_RUNNER` asks for, so while both are online GitHub may give a job to either; that is why step 6 stops the old service first. Mac jobs queue for the few minutes neither is online.

## 1. Lock your home folder (required)

Your home is `drwxr-x---` group `staff`, and new standard users are in `staff`. `~/.omp`, `~/.aws`, `~/.docker`, `~/.config` and `~/repositories` are readable by that group (1,423 world-readable files under `~/.omp` and `~/.o2`). Remove group access first:

```sh
chmod 700 ~
stat -f '%Sp %N' ~            # expect drwx------
```

The runner jobs use `/opt/homebrew` (owned by you, readable by everyone), which still works.

## 2. Create the runner user

```sh
sudo sysadminctl -addUser omp-runner -fullName 'omp CI runner' -shell /bin/zsh -home /Users/omp-runner -password -
sudo createhomedir -c -u omp-runner
sudo dscl . create /Users/omp-runner IsHidden 1      # hide from the login window
id omp-runner                                         # must NOT list group 80(admin)
sudo chmod 700 /Users/omp-runner
```

It is a standard (non-admin) user. Do not add it to `admin` or give it sudo.

## 3. Toolchain for that user

The self-hosted Mac jobs check, but do not install, these (`.github/actions/macos-native-tools/action.yml:37-47`, `ci.yml:476-478`):

- From your Homebrew (you own the prefix, so you install them): `brew install lld@22 uv zstd ninja` and `ln -sf "$(brew --prefix lld@22)/bin/ld64.lld" /opt/homebrew/bin/ld64.lld`. These are already installed for the current runner.
- Per user, as `omp-runner`:

```sh
sudo -iu omp-runner
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain none
source ~/.cargo/env
rustup toolchain install stable --profile minimal   # the workflow then selects the pinned toolchain itself
cargo install cargo-nextest --locked
cargo nextest show-config version                   # must print a version
echo 'export PATH=/opt/homebrew/bin:$PATH' >> ~/.zprofile
exit
```

The 4 remote-mode jobs call only `cargo`, `rustup` and `just` directly (`just ci-lintx-ratchet`, `just remote-seed`, ...). `just` comes from your Homebrew (`/opt/homebrew/bin/just`, 1.58.0, the version `ci.yml:764` pins), so it stays reachable after `chmod 700 ~`; nothing the jobs need may come from your `~/.cargo/bin`, which the new user cannot read. Check the whole set as the new user, from a directory outside your home:

```sh
sudo -iu omp-runner zsh -lc 'cd /tmp && for t in just cargo rustup cargo-nextest uv zstd ninja ld64.lld python3 git; do printf "%-14s %s\n" $t "$(command -v $t || echo MISSING)"; done; just --version'
# every line must show a path; none may start with /Users/enverfrancisco
```

If Homebrew later upgrades `just` past the pinned version, `brew pin just` keeps it at 1.58.0.

The SSH loopback fixture starts its own `sshd` on a random port (`scripts/ssh-loopback-fixture.sh:9-50`); Remote Login does not need to be on.

## 4. Install and register the new runner

As **you** (needs `gh` auth), get a registration token, then hand it to the runner user:

```sh
TOKEN=$(gh api -X POST repos/blyzer/oh-my-pi/actions/runners/registration-token --jq .token)
sudo -iu omp-runner env TOKEN="$TOKEN" zsh -c '
  mkdir -p ~/actions-runner && cd ~/actions-runner &&
  curl -fsSL -o runner.tgz https://github.com/actions/runner/releases/download/v2.338.2/actions-runner-osx-arm64-2.338.2.tar.gz &&
  tar xzf runner.tgz && rm runner.tgz &&
  ./config.sh --unattended --url https://github.com/blyzer/oh-my-pi --token "$TOKEN" \
    --name omp-runner-mac --labels self-hosted,macOS,ARM64 --work _work &&
  cp bin/runsvc.sh ./runsvc.sh'
```

(2.338.2 is the version your current runner updated to: `~/actions-runner-omp/bin.2.338.2`.)

## 5. Run it as a LaunchDaemon

`svc.sh install` on macOS only makes a LaunchAgent for the logged-in user, so write the daemon by hand. Its keys match the runner's own template (`~/actions-runner-omp/bin.2.338.2/actions.runner.plist.template`: `ACTIONS_RUNNER_SVC=1`, `ProcessType Interactive`, `SessionCreate`) plus `UserName`:

```sh
sudo tee /Library/LaunchDaemons/actions.runner.blyzer-oh-my-pi.omp-runner-mac.plist >/dev/null <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>actions.runner.blyzer-oh-my-pi.omp-runner-mac</string>
  <key>UserName</key><string>omp-runner</string>
  <key>ProgramArguments</key><array><string>/Users/omp-runner/actions-runner/runsvc.sh</string></array>
  <key>WorkingDirectory</key><string>/Users/omp-runner/actions-runner</string>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ProcessType</key><string>Interactive</string>
  <key>SessionCreate</key><true/>
  <key>EnvironmentVariables</key><dict>
    <key>ACTIONS_RUNNER_SVC</key><string>1</string>
    <key>PATH</key><string>/Users/omp-runner/.cargo/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
  </dict>
  <key>StandardOutPath</key><string>/Users/omp-runner/actions-runner/_diag/launchd.out.log</string>
  <key>StandardErrorPath</key><string>/Users/omp-runner/actions-runner/_diag/launchd.err.log</string>
</dict>
</plist>
EOF
sudo chown root:wheel /Library/LaunchDaemons/actions.runner.blyzer-oh-my-pi.omp-runner-mac.plist
sudo chmod 644 /Library/LaunchDaemons/actions.runner.blyzer-oh-my-pi.omp-runner-mac.plist
sudo launchctl bootstrap system /Library/LaunchDaemons/actions.runner.blyzer-oh-my-pi.omp-runner-mac.plist
```

## 6. Check the new runner

```sh
gh api repos/blyzer/oh-my-pi/actions/runners --jq '.runners[]|"\(.name) \(.status) busy=\(.busy)"'
# expect: omp-runner-mac online
```

Stop the old service so only the new runner can take the job. Keep its registration, so going back is one command:

```sh
cd ~/actions-runner-omp && ./svc.sh stop
gh api repos/blyzer/oh-my-pi/actions/runners --jq '.runners[]|"\(.name) \(.status)"'
# expect: Envers-MacBook-Pro offline, omp-runner-mac online
```

Then rerun one Mac job (for example the latest omp2 CI's "Rust workspace and acceptance proofs") and confirm in its log that `Runner name` is `omp-runner-mac` and it passes. If a native tool is missing, the "Check provisioned native build tools" step names it.

**The first runs are cold.** `macos-build-state` keeps the warm target directory and the embedded CPython under `$HOME/Library/Caches/omp-ci/$RUNNER_NAME` (`.github/actions/macos-build-state/action.yml:45`). The new user has no cache, so its first run does a full build and fetches CPython; expect it to take much longer than usual. That is not a failure. If the job fails, `./svc.sh start` in `~/actions-runner-omp` brings the old runner back.

## 7. Retire the old runner

```sh
cd ~/actions-runner-omp
./svc.sh stop && ./svc.sh uninstall
./config.sh remove --token "$(gh api -X POST repos/blyzer/oh-my-pi/actions/runners/remove-token --jq .token)"
```

Keep the folder for a week in case you need to roll back, then delete it and the old runner's build cache, which is 28 GB today:

```sh
rm -rf ~/actions-runner-omp ~/Library/Caches/omp-ci/Envers-MacBook-Pro
```

## 8. Enable remote mode

```sh
gh variable set CI_LINUX_MODE --repo blyzer/oh-my-pi --body remote
```

Leave `CI_LINUX_RUNNER` unset: the expression falls back to `vars.MACOS_RUNNER` (`ci.yml:234`). On the next same-repo PR, check that `Error-formatting ratchet (lintx)` and `Runtime symbol and dependency contracts` ran on `omp-runner-mac` and took the BuildBuddy steps (`ci.yml:257-266`).

## Roll back

- Remote mode: `gh variable delete CI_LINUX_MODE --repo blyzer/oh-my-pi` (jobs go back to `ubuntu-24.04`).
- Runner, before step 7: `cd ~/actions-runner-omp && ./svc.sh start`, then `sudo launchctl bootout system/actions.runner.blyzer-oh-my-pi.omp-runner-mac`.
- Runner, after step 7: `sudo launchctl bootout system/actions.runner.blyzer-oh-my-pi.omp-runner-mac`, then re-register the old folder with `./config.sh` and `./svc.sh install && ./svc.sh start`.
