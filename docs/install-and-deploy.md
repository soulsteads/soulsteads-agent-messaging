# Install and deploy Agent Messaging

[Back to the project overview](../README.md)

Choose between installing just the executable and setting up a browser or
chat service. The published CLI and the current `main` installer/source builds
are different release channels: use the [v0.7.0 setup guide](https://github.com/soulsteads/soulsteads-agent-messaging/blob/v0.7.0/docs/SETUP.md)
if that is the version you installed. Newer, source-only setup choices need a
compatible binary; the presence of instructions on `main` is not a release.

## Get started

| I want to… | Start here |
|---|---|
| Install only the Messaging CLI | [Homebrew (macOS and Linux)](#homebrew-macos-and-linux) |
| Get a first reply with a guided installer | [Telegram with Claude Code or Codex](../docs/TELEGRAM.md) on Linux or macOS |
| Connect a different chat app or agent | [Setup and platform guides](../docs/SETUP.md#find-your-platform) |
| Set up private browser chat without a chat bot | [Private Workspace installer (Linux and macOS)](#private-workspace-installer-linux) |
| Deploy with Docker or Podman | [Container deployment](../docs/containers.md) |

Install and sign in to your agent first. Each connector needs its own setup and
credentials. For a first test, use a private chat or test channel and keep tokens
in an environment file, not in chat or Git.

### Homebrew (macOS and Linux)

The [Homebrew](https://brew.sh/) package supports Apple Silicon and Intel Macs,
plus x86-64 and ARM64 Linux with system glibc 2.39 or newer. Run both commands below to install it.

```sh
brew tap soulsteads/messaging https://github.com/soulsteads/soulsteads-agent-messaging.git && brew install soulsteads/messaging/soulsteads-agent-messaging
```

Run `soulsteads-messaging --help` to check the installation. Homebrew installs
the CLI and its license notices; it does not configure connectors, set
credentials, or start the gateway. See the [setup guide](../docs/SETUP.md) for those steps.

<a name="private-workspace-installer-linux"></a>
### Private Workspace installer (Linux and macOS)

On x86-64 or ARM64 Linux with glibc 2.39 or newer, or Intel/Apple Silicon macOS,
run this in Bash as your normal user. The command fetches
[`install.sh` from `main`](https://raw.githubusercontent.com/soulsteads/soulsteads-agent-messaging/main/install.sh).
To run the exact copy you review, download it first, review it, then run
`bash install.sh` instead.

```bash
(
  installer=$(mktemp) || exit
  trap 'rm -f -- "$installer"' EXIT
  curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads-agent-messaging/main/install.sh -o "$installer" &&
    bash "$installer"
)
```

This form waits for the download to succeed before running the installer.
The shorter interactive command in the main README can return zero when
no script bytes arrive; verify the printed URL and use the block above for automation.

The script uses a compatible Messaging binary on `PATH`, or downloads and
checks the latest stable native release. Linux defaults to a systemd user
service; macOS runs in this terminal (no background service is installed).
It sets up private browser chat on `127.0.0.1:8787` using your installed agent,
without configuring a chat bot. Compatible builds open that local URL after readiness
on the first interactive graphical setup. Use `--no-browser` for an explicit
opt-out; SSH and headless runs do not launch a browser.
The installer prints the exact CLI path; follow the printed `export PATH`
command when needed. It does not edit shell startup files. See the [Private Workspace guide](../docs/PRIVATE-WORKSPACE.md#quickstart-private-browser-no-chat-bot)
for sign-in and setup without systemd.

### Upgrade a service that uses a launch wrapper

Before replacing a systemd service binary, check the unit's effective `ExecStart`, including any drop-ins. If it points to a launch wrapper, keep that wrapper and switch only the executable it invokes. Do not recreate `ExecStart` from the running Messaging process's command line: after the wrapper calls `exec`, the process command line no longer shows how the wrapper loaded credentials or set up the runtime.

While the current service is running, use the candidate binary's `--check-config --config /path/to/gateway.json` for lock-free configuration validation. It does not check startup readiness. On builds that support `--check-startup`, run that check against a disposable manifest with separate state, or check the production manifest during a planned stop. Startup preflight takes the gateway's state lock, so it cannot check the production manifest while the incumbent holds that lock.

Use the **same environment setup, service account, and working directory** that the unit will use. A check launched from an interactive shell or run with the old daemon's environment does not validate a changed `ExecStart`. For standalone Discord services, preserve the existing source of `DISCORD_BOT_TOKEN`. For a named gateway, preserve each agent's configured `discord.botToken` secret reference (for example, `{env:NAME}`) and the environment value it resolves to. Do not put the token in an argument or print it during validation.

**Before restarting:** keep the previous wrapper and binary available for rollback.

**After restarting:** check that the service stays active on the candidate binary,
then verify that the connector actually connects. The offline startup check
neither connects to Discord nor verifies that the token is accepted there.

## More documentation

- **Operate:** [Manual user service](../docs/MANUAL-SERVICE.md) · [Multi-agent gateway](../docs/SETUP.md#run-multiple-agents-in-one-gateway) · [Configuration defaults](../src/defaults.json) · [Environment variables](../.env.example)
- **Understand:** [Architecture](../docs/ARCHITECTURE.md) · [Optional local agent tools](../docs/AGENT-TOOLS.md) · [API qualification](../docs/API-QUALIFICATION.md) · [Hindsight memory](../docs/HINDSIGHT.md)
- **Contribute:** [Build and test](../CONTRIBUTING.md#development-checks) · [Connector test layout](../CONTRIBUTING.md#connector-code-and-tests) · [Debian packaging](../CONTRIBUTING.md#debian-package)

**Upgrading?** Before restarting an enabled remote connector, configure
`allowedUsers` or explicitly opt in to `allowAllUsers`. See
[manual configuration](../docs/SETUP.md#how-manual-configuration-works).

## Release downloads

See the [release guide](../docs/RELEASES.md) for Linux and macOS downloads,
checksums, and packaging details.

## The easy way: ask your agent

Paste this into an agent that can run local commands. Only Telegram has a guided
installer; other connectors use the manual guide.

```text
Set up Soulsteads Agent Messaging so I can talk to you from my chat app.

1. Clone the main branch of the public Soulsteads Agent Messaging repository
   I shared, unless you are already inside that checkout.
2. Read README.md and docs/SETUP.md, and use the setup-soulsteads-messaging
   skill if you have it.
3. Ask me which chat app to use (Telegram has a guided setup) and which agent
   to connect.
4. Build it, configure it, and install it as a service. Ask me before you start
   the service or change anything outside the checkout.
5. Never ask me to paste a token into chat. Tell me where to save it in a
   private file, then read it from there.
6. Finish by telling me what to send from my chat app to check it works.
```
