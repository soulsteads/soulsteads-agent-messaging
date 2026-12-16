# Contributing

Start with the [architecture guide](docs/ARCHITECTURE.md) for the message
lifecycle and session boundaries. For connector setup and manual smoke checks,
use the [setup guide](docs/SETUP.md#find-your-platform).

## Development checks

Run `cargo build --locked` and `cargo test --locked` for the self-contained Rust
build and test suite used by public CI. Tests that execute the historical
TypeScript implementation require a separately supplied reference and Bun;
see [reference conformance tests](tests/reference/README.md) for the explicit
`reference-conformance` opt-in. No private reference checkout is needed for the
default tests.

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

