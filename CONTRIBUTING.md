# Contributing to Agent Messaging

You’re welcome here. You don’t need to know the whole codebase or write code to help: a clear bug report, a tested example, or a documentation correction is enough.

## A good first contribution

Try a message in a connector you already use. An example of formatting that looks wrong, a setup step that tripped you up, or a small regression test is a useful first contribution.

Use the [setup guide](docs/SETUP.md#find-your-platform) for the connector you want to test.

If you’re not sure where to start, open an [issue](https://github.com/soulsteads/soulsteads-agent-messaging/issues) with what you tried and what you’d like to change. For a small, obvious fix, it’s fine to open a pull request directly. For a larger design or behavior change, start a discussion in an issue before investing a lot of time.

## Send a pull request

1. Fork the repository and create a branch from `main`.
2. Keep the change focused. Include a test or docs update where it will help the next person.
3. Open a PR against `main`. Say what changed, why, and what you verified. Link the issue if there is one. A draft PR is fine, especially if you want feedback early.

Name the chat app and backend, and say whether you used the real client or a simulator. If it is a display bug, share a redacted screenshot or small sample message.

For a bug report, include the version or commit, the steps to reproduce, and what you expected instead. Use disposable data. Don’t post access tokens, private logs, or security-sensitive reproductions in a public issue; ask a maintainer how to share them privately.

Start with the [architecture guide](docs/ARCHITECTURE.md) for the message
lifecycle and session boundaries. For connector setup and manual smoke checks,
use the [setup guide](docs/SETUP.md#find-your-platform).

## Development checks

Use the checks that correspond to your change:

| Command or guide | What it checks |
|---|---|
| `cargo build --locked` | Compile the native executable with locked dependencies. |
| `cargo test --locked` | Run the self-contained Rust test suite used by public CI. |
| [Reference conformance tests](tests/reference/README.md) | Optional comparison with the historical TypeScript implementation, requiring a separately supplied reference and Bun (`reference-conformance`). |

No private reference checkout is needed for the default tests.

For the optional in-process agent-request API and its test coverage and
limitations, see [API qualification](docs/API-QUALIFICATION.md).

## Connector code and tests

Connector implementations live under `src/connectors/`; Matrix-specific modules
are grouped under `src/connectors/matrix/`. Connector unit-test bodies live under
`tests/connectors/` and are included as test-only modules so they can exercise
private helpers without expanding the production API. They run with `cargo test
--locked --lib`; the other root-level test files remain integration tests.

## Debian package

Build an amd64 `.deb` from a Git checkout on Debian 13 or Ubuntu 24.04. Install
`build-essential`, `binutils`, `pkg-config`, `cmake`, `libssl-dev`, `dpkg`,
`python3` (3.11 or newer), and Rust 1.100.0 via `rustup`.

```sh
scripts/build-deb.sh dist/debian
```

The package installs `soulsteads-messaging` under `/usr/bin` and preserves the release
license and dependency notices. Install it with `sudo apt install ./dist/debian/*.deb`
from the checkout. Installation does not create or start a service. A build
reflects the build host’s library ABI; use one of the stated distributions for
portable artifacts. The release workflow also builds a downloadable test `.deb`
on pull requests or manual runs, without attaching it to a GitHub Release.

You don’t need to run the whole CI matrix for a first PR. If you couldn’t run a relevant check, just say which one and why. See the [CI workflow](.github/workflows/rust.yml) for the full setup. Contributions follow the repository’s [license](LICENSE).
