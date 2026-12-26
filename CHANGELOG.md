# Changelog

## Unreleased

- Configuration errors are now specific instead of generic or silent: a
  malformed auto-discovered `soulsteads-messaging.json` fails by name on
  `--serve` instead of falling back to defaults, single-agent
  `--check-config` rejects unservable configs (unknown or command-less
  `acp.defaultBackend`, an enabled connector without credentials, or no
  connectors enabled), wrong-typed settings are errors while unknown
  settings warn by name, a missing `{env:NAME}` variable is reported by
  name, and `service install` refuses a `--config` file that does not
  exist. Rerunning `workspace setup` after editing the manifest keeps the
  edited manifest instead of failing. See [setup guidance](docs/SETUP.md).

- `telegram.nativeCommands` now defaults to `true`. After upgrade, a Telegram
  bot that does not set it syncs the scoped command menu for authorized
  private chats, receives `callback_query` updates and shows model-picker
  buttons. Set `telegram.nativeCommands` to `false` and restart to opt out. See
  [Telegram](docs/TELEGRAM.md).
- Add opt-in one-time owner enrollment for the private Workspace. The existing
  Workspace access key keeps working for browser sign-in after an owner is
  enrolled; rotate it if it may have leaked. See
  [Private Workspace](docs/PRIVATE-WORKSPACE.md#optional-one-time-owner-enrollment).
- Add owner-enrolled, write-only Telegram credential replacement with live
  apply, non-consuming readiness checks, and a safe stop when credential
  publication cannot be confirmed. See
  [Telegram](docs/TELEGRAM.md#recover-from-an-unconfirmed-credential-write).
- Add private native model pickers and help for Slack, Discord and Mattermost,
  and an optional Mattermost native-command callback receiver. See
  [Mattermost](docs/MATTERMOST.md).
- Separate connector setup completeness from observed live health in the
  Workspace configuration view.
- Native model pickers on Telegram, Slack and Discord now say when a request is
  running instead of ignoring the selection, and Workspace slash commands
  explain why they cannot run.
- Grouped chat command previews require explicit opt-in with
  `toolMessages.showCommandPreview: true`. Existing explicit opt-outs and the
  Telegram OpenCode-only opt-in are respected. The display-only preview masks
  recognized credential values before truncation; the filter is best effort,
  not a guarantee against secret disclosure. See [setup guidance](docs/SETUP.md).

## 0.7.0

- Qualify release packages for Linux x86-64 and ARM64, and for macOS Intel
  and Apple silicon. Add a native Debian package for Linux ARM64.
- Install and smoke test the four native archives and both Debian packages.
  Retain locked license and notice text, MPL source references, and the
  aggregate release checksums and build provenance.
- Stage trusted main artifacts before publication. Verify the exact existing
  assets on publication without launching another build.

## 0.6.1

Changes since [`v0.6.0`](https://github.com/soulsteads/soulsteads-agent-messaging/releases/tag/v0.6.0), peeled to [`ecb58f2`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/ecb58f2fb4f4317d19323af957aa8820930b9e9c).

### Highlights

- **Local Workspace setup:** `soulsteads-messaging workspace setup` configures a
  local browser workspace and checks the listener port before creating first-run
  state. The Linux x86-64 installer verifies the archive against the release
  checksum before handing off to setup. See [Private Workspace](docs/PRIVATE-WORKSPACE.md).
- **Chat connectors:** Tool activity and typing are more consistent across
  connectors. Matrix retains file labels when tool arguments are hidden, and
  Telegram command previews can be controlled independently of tool arguments.
- **Release packaging:** Release workflows build a Linux x86-64 tarball and
  amd64 Debian package, plus an Apple Silicon macOS tarball. Intel macOS builds
  remain opt-in, and macOS binaries are not signed or notarized. See
  [release downloads](docs/RELEASES.md).

### Upgrade notes

- Back up Workspace state and native agent session stores before upgrading. If
  upgrading from before v0.6.0, read its SQLite migration and rollback guidance
  below before restarting.
- Set `toolMessages.showCommandPreview` to `false` if chat activity should not
  include literal command text. Review [setup guidance](docs/SETUP.md) and run
  `soulsteads-messaging --check-config --config "$CONFIG"` before restart.

### Included public commits

All 18 commits on the public default branch since `v0.6.0` are listed
in oldest-first topological order. Unmerged branches and the release-preparation
change are not included.

- [`308e768`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/308e7684ee34a4136e2bba2a55b7062b4906cd09) Run Linux default and agent-network CI in parallel
- [`af40c30`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/af40c30fb5ff6b2f4ce4160a7cd1df01a7475be3) Run agent-network CI only when manually requested
- [`235b6e4`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/235b6e4b1f0c7a60ea1956e520f38b7a647cdce6) Run macOS Rust CI only when manually requested
- [`db7f64e`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/db7f64e81f00cb560a98b19d02d47a664c9316fe) Separate Workspace tool activity and durability tests
- [`af209d9`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/af209d975778091ee94be19c1b76635b5006df20) Simplify onboarding docs and separate contributor instructions
- [`2893987`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/2893987066688c7f83098f22cdda7d8557092154) Build and attach macOS and Debian release downloads automatically (#205)
- [`0e977ac`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/0e977ac68409c39a274ebf4b8069099b556e9f09) Use a transparent blue Agent Messaging icon in the Workspace (#212)
- [`d8ab484`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/d8ab4842582a2becbd9602a0ed2e4ba89f92e897) Make Intel macOS packaging opt-in
- [`4d90b0b`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/4d90b0b7f83a9071237dedfcb2a5b59603886e8c) Verify and document the manual Intel release option
- [`843edef`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/843edefddd4273630edac12d56653b3861989029) Cache Linux Rust dependencies and cancel superseded PR checks
- [`f7c6182`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/f7c618267d9c0b1cc77a6d362f2c2518061afeaa) Add native local Workspace setup and a thin Bash installer
- [`ff239fe`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/ff239fee8bdeef9d6cb7eaea1592337b8b43c71d) Check the Workspace port before creating first-run state
- [`297465e`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/297465e1173615b9e12f972337f0b707f2b41c9f) feat: align chat tool activity and typing across connectors
- [`0fa6333`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/0fa63337285452bf6e9c066035ef53cc22c7af0e) fix(matrix): restore file labels with hidden tool arguments
- [`d1e151d`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/d1e151d1ee1083e684819e3d9a41b8890b09454f) test: align write-tool presentation fixtures
- [`0da3f6a`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/0da3f6a9563c671182a6543e8ceb452fcd3dd77c) fix(workspace): avoid Linux-only warnings on macOS
- [`a4ef431`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/a4ef43174ad9d8bae65ecf7e88bc57c4f6ab3f68) test(telegram): verify independent command-preview settings
- [`9562dd7`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/9562dd7e5e030b052e20e188d38587cf2379d316) ci: cache compiled upstream dependencies

## 0.6.0

Changes since [`v0.5.0`](https://github.com/soulsteads/soulsteads-agent-messaging/releases/tag/v0.5.0), peeled to [`ba1a68a`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/ba1a68ab34381b41f37bee6d68f5a200af659c61).

### Highlights

- **Private Workspace:** Saved transcripts move from JSON to SQLite. Workspace
  Help opens separately and serves the guide bundled with the running build.
  Drafts, focused downloads, and recent per-turn tool activity stay available
  across more browser interactions. Unchanged chat polls no longer return the
  full transcript, and oversized attachments are rejected before starting a turn.
- **Chat connectors:** Group tool activity and repeated-call status across
  Mattermost, Matrix, Telegram, Discord, and Slack. Preserve more Markdown
  formatting across split replies, add opt-in Telegram command menus, and improve
  Discord Gateway readiness and reconnect diagnostics.
- **Setup and operation:** Stricter `--check-config` diagnostics catch invalid
  configuration and unready Workspace listeners; rejected one-shot CLI requests
  exit nonzero. An optional non-root native-agent container and a credential
  presence check support staged container cutover.

### Upgrade notes

- Back up Workspace state and the native agent session stores before upgrading.
  The first startup migrates the active `workspace.json` to SQLite and keeps an
  exact copy of the old JSON as `workspace-v1.json`. An older binary cannot read
  the SQLite file; downgrading requires restoring the pre-upgrade backup. See
  [Workspace backup and recovery](docs/PRIVATE-WORKSPACE.md#data-and-recovery).
- Review command-preview settings before restarting chat connectors. On this
  baseline, grouped previews may contain literal, unredacted command text even
  with general tool arguments disabled. Set `toolMessages.showCommandPreview`
  to `false` to suppress command text while retaining status. See
  [setup and upgrade guidance](docs/SETUP.md).
- Run `soulsteads-messaging --check-config --config "$CONFIG"` before restart.
  For a container move, follow the [cutover guide](docs/containers.md) to preserve
  session state and avoid overlapping consumers.

### Included public commits

All 75 commits already on the public default branch since `v0.5.0` are
listed in oldest-first topological order, including merge commits. Unmerged
branches and the release-preparation commit are not included.

- [`b7d4f9a`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/b7d4f9a3b0c3fb7c6741e0d60ec3e3db3893af40) Store private workspace transcripts in SQLite
- [`030d4a9`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/030d4a911d470be97545b17f55873b2d0f769c6b) Bring deployed chat formatting and tool notices upstream
- [`958e83f`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/958e83f8d199c526a79f6f9ba17f2190aa27d4e9) Keep Telegram skill notices without exposing skill names
- [`985cbc5`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/985cbc518493db80f5bfc55f5105ea156ad3a2bb) Allow safe skill names in compact Telegram notices
- [`d3548f7`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/d3548f71cdf42c5e51edc9b219b752714d08d845) Align Telegram wire tests with reply and model presentation
- [`f9efce5`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/f9efce5382b501c6ffc0ff3efc697d8d1ef25c8c) Fix native OpenCode command previews and Telegram tables (#109)
- [`dcb67b0`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/dcb67b0ca86923e60f518e185a2ff4c6359bd380) fix(workspace): preserve reading position during history updates
- [`31f6ce1`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/31f6ce1c4d051461281e3c143f383da1785028c8) Merge pull request #103 from soulsteads/feat/workspace-sqlite-transcripts
- [`21a0d3b`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/21a0d3b6ec7c21827f6fea103024e390817e8455) Render tool activity for Slack and the web workspace
- [`203e998`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/203e998aa0e4f93692c805b703b83480af57eeab) Cover Slack presentation and visibility in policy tests
- [`fa2a648`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/fa2a6481e81f4052934600cdd12966c05bbf8279) Recover missing Pi sessions on explicit backend selection
- [`266a3e4`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/266a3e4a6dbce8a110483b8436c532f65e1b90c0) fix(slack): preserve complete tool activity pages
- [`74fa270`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/74fa270d9bdf530ffbb9c20533acca3a1422a914) Merge pull request #118 from soulsteads/feat/slack-web-tool-formatting
- [`2207b8a`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/2207b8a9f2acdc21d2016f2c702a88f1a86997f7) Split Bridge runtime into focused modules
- [`1d720aa`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/1d720aac4eb9ac200830e511d7658de7c4e836ac) Split ACP client into session, process and output modules
- [`10b6ec7`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/10b6ec710ffcf3b222ea896560d73696436789eb) Preserve Telegram reply formatting across message boundaries
- [`25a6623`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/25a6623e775d0d5bab4fe3c0d1d2e44bc4dbbdbb) fix(telegram): bound rendered replies without splitting graphemes
- [`8fe1523`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/8fe152361d7581c4427222c5217231a3a996e8d3) fix(telegram): avoid blank rendered reply chunks
- [`e0d1e4c`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/e0d1e4c8db4d5848f1d125e1f217f1fa18203389) Add opt-in native Telegram command menus
- [`4a1235b`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/4a1235b5c51c4be8d246bf9802c79cc1ead14df7) test(config): cover Telegram native command menu defaults
- [`dffece0`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/dffece0e8929b88d2f5d1fbe79d022c3b7ab4b00) fix(cli): explain missing service install options
- [`7d84fb8`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/7d84fb8bd16a3b77f3b190c1d72d70a71c4542b3) fix(setup): report a LaunchAgent left installed after failed start (#129)
- [`b4fa764`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/b4fa764bd55184508b53eca7fd248294375bf1d0) docs: clarify connector setup and Workspace recovery (#128)
- [`3ce8a29`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/3ce8a29532e0dde9269db00fbcbc377e3e1629a2) Document setup for each messaging service (#131)
- [`a66d522`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/a66d522041b154eb2918eb1aad3b8dcd236c84f1) Record Telegram dispatch and reply delivery outcomes
- [`81e8790`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/81e8790e287f4eb0881118386a79e884d7e19d01) fix(telegram): confirm complete final reply delivery
- [`1da672b`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/1da672bf75ee8cc423899ff1979740327a5f8f27) [verified] fix: preserve chat reply headings and Telegram code lines
- [`82fd8b2`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/82fd8b2789c405e448c164b17b6e6fa15f701713) Fix Slack quoted fenced code rendering
- [`3aab494`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/3aab494bfc60d4317faafa3e3cf2910a4d7396bb) Fix Telegram code blank lines at message boundaries
- [`2959664`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/29596645c2abe16f348fc754b154492a4356ea88) fix: preserve formatting across Slack and Discord reply chunks
- [`a1881b0`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/a1881b009a87ea9dc57c31eb08b71e7a62d66d64) fix: resolve Markdown reference links before splitting replies
- [`f9e2091`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/f9e2091af19abe1d8640335170c97b70c100d048) fix(telegram): preserve fenced code language
- [`fd39c94`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/fd39c948615b2118af145606ca7919d62976fbf5) Preserve Workspace composer focus through sending and draft refresh
- [`97207b4`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/97207b4ffa4958501948f07fd4c3eb2c80c2daee) Build an optional non-root native agent container
- [`b8be8ed`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/b8be8ed3ee4dc6354ae65606e0dc17025c50b511) Give the non-root harness user a private XDG state directory
- [`2490d6f`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/2490d6f3916b3baf025ddd5abaa0a23eb5915c37) Provision disposable harness smoke volumes without tmpfs UID options
- [`0389f90`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/0389f90073bb4e64878a021279c791f99282389e) Reply to the Discord prompt when uploading generated files
- [`f49d370`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/f49d3706b9ed4760565408e043a6932c25db9894) Document Discord reply and generated attachment permissions
- [`0d9ef32`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/0d9ef320a263fe636f0b55ba3af0ed5542925e05) Group Mattermost and Matrix shell activity with explicit outcomes
- [`b95e6ba`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/b95e6ba20b047efd04fa62960ee97baccf9ee6f9) Qualify grouped shell activity for Codex and Claude Code
- [`d8fee2e`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/d8fee2ed503de8391b319653444b7f60150eec9a) Settle unfinished activity and preserve selected tool output
- [`d140c2f`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/d140c2f17665a0b149f73a53c965c49dee3c7e1a) Enforce Slack DM policy and Discord channel allowlists
- [`036f94b`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/036f94b2e214144964116b5a75c88ca5cd6df0d4) Preserve Discord cooldown replies after conversation admission
- [`39e8145`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/39e8145ecca988c72b6c654f8b2e09041e0318a6) fix: make config preflight strict and actionable
- [`0683edc`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/0683edc850c7da52ac3608850f39f7dc02075374) fix: include tool progress in Slack fallback text
- [`c8e61e3`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/c8e61e39801917465403caa21a0ae82d31e10463) Keep Workspace drafts open when visiting Help
- [`ad79217`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/ad79217a348c552bee17a5392babc9052bbf0aa1) Document native-to-container credential and session cutover
- [`dec9f3f`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/dec9f3f575d774bd9cb9c8725d6158645ff6d373) fix: validate private workspace listener and login readiness
- [`d306504`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/d30650481394b478eea259810e20fc98ee4730ea) Limit port conflicts to overlapping literal addresses
- [`c9e9e51`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/c9e9e5157fd0e9a64a4ef6d4d1f4305b7dc2cf83) Provision the browser fixture before checking Workspace readiness
- [`957923c`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/957923c7ce1f2611138dd6ac4d9387c82e06ea90) fix(workspace): clear the pending Stop notice on turn settlement
- [`ecc384c`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/ecc384ce162214f3a20d95c2dffbfd42642a1563) Preserve focused Workspace downloads when the latest page rolls
- [`555f95b`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/555f95b1e85bfb42ade821b04cbf1a5799f44ba1) Serve the Workspace guide bundled with the running build
- [`060215e`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/060215e4e2320541463bb3cfe1d72a538f68161d) Warn before unloading an unsent private Workspace draft (#93 feature branch)
- [`b0faae8`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/b0faae8c01e64a5abcb3496b13d5500f93dace0e) Reject known-unsent Workspace turns with missing absolute backends
- [`46cf57a`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/46cf57afd2784178876eedd1c4d894b471c1be4e) Keep the visible Workspace turn anchored during viewport resize
- [`6250c84`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/6250c84fbecb7656c103ae1474ab1a7e45647d87) Keep floating widget drafts out of the transcript until send (#92 feature branch)
- [`1a81459`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/1a81459b7be3398580088d929f62ce4c9e8bd96c) Report rejected one-shot CLI requests with a nonzero exit status
- [`b9477c7`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/b9477c74146c3aaf14ea725cf65d3392f0573a56) Skip unchanged Private Workspace chat poll responses
- [`2887f18`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/2887f1828b4db391577e545e6336f03d82c654ce) fix(workspace): enforce transport-aware image budgets before admission
- [`7c45b86`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/7c45b8675bc656318c3970847a148b1a269b6d49) Assert native Mattermost read notices in wire replay
- [`3236a9f`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/3236a9ff422141bd5e564c26c34878a54266d3e5) Keep recent Private Workspace tool activity with the turn that produced it
- [`d75179a`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/d75179a92e058d88b2d26158b8976f1caeed1847) Preserve underscores inside identifiers in web replies (#189)
- [`1921373`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/1921373f4c7e7489dfa533649618d796adf08ae8) Share grouped shell activity across all five chat connectors
- [`b0506dd`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/b0506dd33e3ae503b94528bee20c5c0e6b98b0bf) Verify grouped activity and reply routing in connector wire replay
- [`63cb586`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/63cb58629605cb1eb1262059380761e26c803a88) Keep Telegram OpenCode command previews opt-in
- [`f82ee50`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/f82ee5035ad8608d0ec6fd07cbab6790a1d41862) Show command previews without tool output by default
- [`fbb207b`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/fbb207b977d40706b0c1e0a55e0f0859f85fe69c) Preview ordinary command syntax without exposing argument values
- [`3bf4f50`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/3bf4f50cddc9fd1a70b382dc7a5987f17a67db93) Support exact operator-approved command previews
- [`b9fb721`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/b9fb7212e207d35496555f7baef63d25df675373) Show bounded literal commands with a preview opt-out
- [`4239e9e`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/4239e9e4f30708ed611c37cbd3b9566bc66626e2) Honor output-only privacy and preserve Telegram repeated-tool status
- [`755babe`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/755babecd1b1225bb56d9a4bcea1f9607ecb787c) Normalize Discord Gateway URLs and report safe connection diagnostics
- [`2c0e41e`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/2c0e41e1a16425dab4e7d5d3ee56edd43a1a7e17) Report Discord TLS failures and missed heartbeat ACKs accurately
- [`25ece33`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/25ece335fb92071eb2915bd5d922c7d81594966d) Share repeated non-shell tool status across chat connectors
- [`08fc321`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/08fc321b53c639298e85038c042a0ead84d7b11d) Keep repeat namespaces distinct and settle interrupted tool groups

## 0.5.0

Changes since [`v0.4.0`](https://github.com/soulsteads/soulsteads-agent-messaging/releases/tag/v0.4.0), peeled to [`32660af`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/32660af4a43b8b9bbf261a24e8584c9616bc51c3).

### Highlights

- **Private Workspace:** Use a separate, opt-in browser app with one direct chat per
  configured agent, saved conversation history, live progress, and tool activity.
  Sign in with a workspace access key on a trusted local computer over loopback HTTP,
  or use a dedicated private HTTPS origin. HTTPS also supports proxy authentication.
- **Multi-agent gateway:** Configure multiple agents in one gateway and bind
  incoming chats to the intended agent. The standalone web chat and embedded widget
  have updated controls, clearer attachment errors, and better keyboard focus handling.
- **Slack and connector reliability:** Add Slack Socket Mode; improve Telegram replies,
  attachments, and rate-limit handling, Matrix message behavior, and Mattermost turn
  outcomes. Keep Telegram and Discord typing active during long agent turns and
  use consistent tool activity labels across connectors and the workspace.
- **Setup and packaging:** Add native profiles and manually activated user services
  on macOS. The updated setup skill guides harness selection, configuring one or
  more connectors, and verifying each connector before use. CI builds and checks
  an amd64 Debian package for testing; the GitHub
  Release workflow publishes the licensed Linux x86_64 tarball and `SHA256SUMS`.

### Upgrade notes

- Back up gateway configuration and state. Preserve agent IDs, connector bindings,
  and enabled build features when rebuilding. Before restarting a service, check the
  configuration with `soulsteads-messaging --check-config --config "$CONFIG"`.
  See [setup and upgrade guidance](docs/SETUP.md).
- Private Workspace is disabled until configured and is separate from `/chat` and the
  widget. To use the built-in sign-in, set `browserLogin: true` and issue a separate
  workspace key. Keep direct HTTP on `127.0.0.1`; use a dedicated private HTTPS
  ingress for other devices. See the [Private Workspace guide](docs/PRIVATE-WORKSPACE.md).
- Web origin allowlists require exact origins (scheme, host, and port when applicable),
  not wildcards. Recheck the configured origins before upgrading a Web connector.

### Included public commits

All 65 commits already on the public default branch in this release range,
including merges, are listed in oldest-first topological order. Unmerged branches
and the release-preparation commit are not included in this list.

- [`482e2e0`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/482e2e036a325f6c2f529abfd29f60d24f06ee44) build: add Debian binary packaging
- [`6a6683c`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/6a6683cb2e7122bde66a8443548b29473d6eb1c8) test: verify Debian prerelease version ordering
- [`ae3e64a`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/ae3e64add71b1f04a50f09ded7f4a5b178b623a2) [verified] Add multi-agent gateway bindings
- [`ce9725a`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/ce9725aa10085b530ea5535a6125e68635e5c91e) [verified] fix(gateway): require exact Web origins
- [`d15baa6`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/d15baa6339eeb9602e9a8facc0cd39f5c75496ad) docs(mattermost): correct service dotenv and preflight
- [`cb6dba9`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/cb6dba902f2e6fd2d9a5afc143277a03149662a7) docs: clarify Mattermost dotenv working directory
- [`33547fd`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/33547fdbc8db79e05b8f89e15d665c8712755678) docs: add a high-level architecture guide
- [`38f5b74`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/38f5b74f0c83f325fc4b557642759e8d33672da6) Prevent accidental sends from the web chat composer
- [`015a415`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/015a415f78bd7e6d8c1fb14ecff55fb138ebe89e) Test dedicated private workspace ingress authentication
- [`dcdbb95`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/dcdbb950aba568a4d3272f1db0a62845020e5038) feat(ui): refresh the chat page and widget
- [`83b42a9`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/83b42a9cca2ba8dcd8874a6250e973cc8709c77b) fix(web): improve chat focus and preserve Send themes
- [`49b0d9a`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/49b0d9a1639b329e3eb6a6acf224c6abf0c107b3) feat(web): add standalone browser chat controls
- [`4ecdc54`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/4ecdc5442b5cf81f7fd50444b3ccf9db1a5ea138) feat(workspace): add an authenticated private messaging workspace
- [`c46d787`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/c46d78791cfa271660ef6df638f26a8ba5b500b3) Use the Agent Messaging favicon in both browser interfaces
- [`8533c44`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/8533c440caf07ddc22d8721a81a175b09621105b) test: import Pi schema type directly from typebox
- [`2d00bf6`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/2d00bf6fdd07728bb9002e789074bfb6f6d4c4f2) test: pin WhatsApp SDK version in loopback fixture
- [`db595b8`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/db595b8dbb5ce4e9db1dbc8a5e6dd01baed047a4) feat(workspace): filter saved conversations
- [`5417d52`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/5417d52a842971b1be99ad64fd31f78d2c81464b) feat(workspace): modernize the private messaging UI
- [`127e402`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/127e4028a860307e57e10303fb4c49f83c4d88e5) fix(workspace): expose the initial turn status to assistive technology
- [`a5b57ac`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/a5b57ac77891ec09ee24669f5bc5e9a30ae24cb3) feat(workspace): modernize private live chat
- [`e0b1463`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/e0b1463587f460d5238a05213cf33f1a4e477cef) fix(workspace): reconcile unconfirmed approval decisions
- [`39c72ea`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/39c72ea2ee75ac127972ea5bcd16ddfe6f1b5a3a) docs: Preserve Messaging features and bindings during upgrades
- [`2de9b72`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/2de9b7239419be27dd75f1e86a10c42bc542c4e6) feat(workspace): add direct agent chats and tool activity
- [`9ccbc78`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/9ccbc78344e1af6d725d98eadf7fab1622e80848) fix(workspace): hide console labels when arguments are disabled
- [`f65ea22`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/f65ea224081e382b032473bbb06d4c1d8b73de65) docs: remove the Apache license template appendix
- [`3c70858`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/3c70858a0a9b858cc9f4d8122fb3f71597ccd602) [verified] Stabilize workspace and native question CI tests
- [`30f461c`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/30f461c08fd8f0bd72b704e04f82354e19446e97) Retry plain-text Telegram rate-limit responses
- [`11e1bf1`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/11e1bf1ccbc6373777558cb65a7d04280aa7422d) Complete Slack Socket Mode messaging support
- [`4fbbc91`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/4fbbc919279fae4dab8a5ea9b3de16e6a0755082) Fix Slack wire fixtures in platform transport tests
- [`36d0910`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/36d091081163ff7822e5eb661153715f0c1db5a8) test(slack): update lifecycle and wire replay fixtures
- [`50d7537`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/50d753768793b6b8e94b22845ca70302c9f9cec9) Show typed ACP prompt throttling to chat users
- [`1656787`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/16567878b75dd38f6dfbdce2e320bde8cd7da44a) fix(slack): isolate missing credentials at startup
- [`a65eede`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/a65eedea4dced2afb1a4e5a619042c712cbcbdc3) Explain what Messaging connects and align the chat interfaces
- [`703adea`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/703adea17608994db4e53e6a2b339add66901b73) fix(web): announce browser attachment validation errors
- [`eea3ee4`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/eea3ee473c1c6f31e0c3b3ba2da1edcf294c02bf) fix(web): restore focus when closing the floating chat widget
- [`0127aa0`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/0127aa0570c880cabe0c74be346e75766429d0e5) test(web): scope header focus checks to the header controls
- [`8d35a0f`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/8d35a0f82cb887227a4da8939aee4e6629c6b8b8) Support native Messaging profiles and services on macOS
- [`4aa259b`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/4aa259bb283f6c6ad485d6630f163a1d6cefbe6e) Document manually configured Messaging LaunchAgents
- [`ef76097`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/ef76097499dec05a74eed65f421fd4fcba763f55) Run Messaging ACP fixtures with the CI Python interpreter
- [`c8348f6`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/c8348f69b947d8d60efcfeb7d0ff78b27779b643) Allow for OpenCode fixture startup on hosted runners
- [`aa6d172`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/aa6d172b53b6e8f04fc312850c569b9065379089) Separate the OpenCode fixture startup and RPC deadlines
- [`5315ed7`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/5315ed7d734b963de480c29bc4a27d0ccc7f303c) fix(service): require explicit macOS service activation
- [`d7a079e`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/d7a079edc32d2693d3c4ba68b3bd22373630eaaa) fix(web): keep standalone chat drafts editable while offline
- [`ebd5bd3`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/ebd5bd3daab2293c77b98737ded51ccec2ba5035) fix(web): time out stalled relay registration
- [`5ce40e0`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/5ce40e0f3224bd3fa73af0ece8cb5115c88d829e) Align the Private Messaging workspace with the Soulsteads console
- [`b590534`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/b59053494eaf3a04c82d2861ca35a97ce4aad152) [verified] Refresh Telegram and Discord typing during agent turns
- [`381900c`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/381900cf227c0461cff14714e18fdabeda67dd8e) fix(chat): keep typing active through live tool output
- [`a115b3a`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/a115b3a3890b72be10139056653a96146c6235a6) fix(workspace): validate socket paths and recover chat drafts
- [`db42059`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/db420599c00ead62af3b55ecc262b71f325b5d09) fix(connectors): preserve Telegram and Matrix message behavior
- [`7f19d84`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/7f19d84d8c868821e187ba8f14a0678c870001b7) fix(telegram): preserve cancellation and report missing attachment paths
- [`051b466`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/051b466a5163f120ebb5b4ae0e546984db4a0803) [verified] fix(workspace): show draft recovery after an unconfirmed send
- [`3973668`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/39736682e59fc81a456625fb4a73d06a26643579) Merge pull request #82 from soulsteads/fix/private-workspace-recovery
- [`c26134a`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/c26134abd5e424ac6358ff268f64ff971f417782) fix(mattermost): clarify turn outcomes and preserve graphemes
- [`0ba839e`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/0ba839e6e9207b96370e76117011ab7bf2202be8) Merge pull request #83 from soulsteads/fix/mattermost-reply-and-reset
- [`8a6e77b`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/8a6e77b182b22669afee4bd50c5437c8426aa059) [verified] fix: unify tool activity labels across chat surfaces
- [`0a02e23`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/0a02e239cd789e6cb4be5a9f9e1dd3f6b7a330e9) [verified] fix(matrix): wait for late read input in event notices
- [`4074312`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/4074312a6d891078e243a0d20ec44a0a4ebfc4b3) test: verify unified tool labels in connector fixtures
- [`e0883da`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/e0883dab43934efb65707d69705f23f3204088cc) Merge pull request #84 from soulsteads/fix/native-harness-tool-notices
- [`2076f7d`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/2076f7d166df8dc722796036a43f87fa8c07576f) Polish the Private Workspace conversation layout
- [`3e0260b`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/3e0260b623d95bb306605959643b7cb7591778b7) Keep short workspace chats and tool details reachable
- [`544f3e8`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/544f3e8f549f7544564fe8e6d705b112cc2ff4d8) [verified] feat(workspace): add a dedicated sign-in page
- [`696da30`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/696da3072a0442112a45cffdf27e6068518bd1ea) feat(workspace): use owner access keys and serve loopback HTTP
- [`f113470`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/f1134705108f8c66f8a4c9953942275a80b81420) ci: refresh Playwright pin for workspace browser checks
- [`4fe8f07`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/4fe8f074c52a014e57a186b4e27c1dd4bc4f523c) docs: guide Messaging setup across chat connectors
- [`6da5eb6`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/6da5eb6bc2e83fa9fa1f369852387da5c7d7e60a) docs: align Messaging setup skill license with the project

## 0.4.0

Changes since [`v0.2.0`](https://github.com/soulsteads/soulsteads-agent-messaging/releases/tag/v0.2.0), peeled to [`baa57df`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/baa57df107b3d4062f6e78817b7aa51a9a3ace77).

### Highlights

- Add `service install --user|--system [--run-as USER] [--dry-run]` for ordinary,
  manually controlled Linux systemd registration. It previews safely, uses an
  explicit gateway configuration and working directory, writes a fixed unit
  target atomically without clobbering, and never enables or starts a service.
- Require a named non-root identity for system units. Generated units have no
  credentials or `EnvironmentFile`; credentials remain in the gateway working
  directory and are read only when the gateway itself starts.
- Queue durable review requests, recover Mattermost threads after ACP disconnects,
  preserve Matrix tool approvals during active turns, and fix concurrent connector TLS.
- Add Docker and Podman deployment guidance plus release-asset and package
  qualification in CI.
- Add read-only local settings inspection and validation, including Telegram
  Skillstore receipt-directory validation.

### Included public commits

All 15 commits already on the public default branch in this release range are
listed below. Unmerged branches are not included.

- [`27657bd`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/27657bd2f59a3b943fd7b9fcb6860a82ec6946d0) Harden connector access and native ACP messaging
- [`e9b2ccf`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/e9b2ccfd13f6fc3ec7b71e8b66f13cb8de31ca26) chore(release): prepare v0.3.0
- [`ad3267c`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/ad3267ce020054bb768f6f58b3cc885c091844a5) fix(matrix): keep tool approvals reachable during active turns
- [`4fbbbad`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/4fbbbad1cdd5ec487018800b2fc692f34d9e9e48) test: use synthetic identifiers in public fixtures
- [`5581762`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/55817627d30e2eb4509cca18e47d9f7d8bb44cd6) feat(mattermost): make threaded conversations recoverable
- [`bb44479`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/bb44479c216e4f55966e39d381fcd1552355d5b4) fix(mattermost): reopen saved sessions after ACP disconnects
- [`0fa9d31`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/0fa9d31ef4868a68536d4aa2f49408c26923259c) feat: review Skillstore proposals in Telegram
- [`857529f`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/857529f84dba4fe2f8f83119bb2163858aff9b40) feat: add Docker and Podman deployment
- [`25a6393`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/25a6393cf1e116f9223416e06ab30bba3cdea0a3) feat: queue durable review requests between agents
- [`8b04f14`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/8b04f14feecc8f099d85146b7767d1ec17d46374) [verified] Fix TLS for concurrent messaging connectors
- [`6a5f3c0`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/6a5f3c0e2b9199e63cb4e81dbcab83df4638c3c6) ci: build licensed Agent Messaging release assets
- [`a657c43`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/a657c43c36037a8c49c5ecf3cef65effc42346fc) fix(ci): validate the complete release asset handoff
- [`85cdbd1`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/85cdbd1fb9f119c965cfb1980b99045c6f56de8d) fix(ci): qualify packaging when release inputs change
- [`8ef19df`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/8ef19df2ad57e8cc0271d751beb3367f48f5f3f2) feat(cli): inspect and validate local messaging settings
- [`02ef08a`](https://github.com/soulsteads/soulsteads-agent-messaging/commit/02ef08ac00f76f7a7822cb814cc3060e87df5d73) fix(settings): validate Telegram Skillstore receipt directory
