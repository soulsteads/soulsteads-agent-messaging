use anyhow::{Context, Result, bail};
use clap::{ArgGroup, Parser, Subcommand};
use soulsteads_messaging::{
    config::{self, boolean, string},
    connectors::http::Platform,
    runtime::{Bridge, Event, SessionRetentionPolicy},
};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, BufReader};

mod cli_images;
#[cfg(unix)]
mod cli_setup;
mod connector_lifecycle;
use connector_lifecycle::{ConnectorStops, PreparedTask, TaskOutcome};
mod startup_diagnostic;
use cli_images::Console;
use startup_diagnostic::{Failure, Phase, ResultExt};

#[derive(Parser)]
#[command(
    version,
    about = "Chat and bridge layer for an existing agent runtime—not a runtime or workflow engine.",
    after_help = "Read-only settings: soulsteads-messaging --settings <list|validate|get> --help"
)]
struct Arguments {
    /// Run as an ACP adapter for the named backend instead of serving chat.
    #[arg(long, value_enum, conflicts_with_all = ["config", "check_config", "check_startup", "check_session_paths", "serve", "no_images", "prompt"])]
    acp_adapter: Option<soulsteads_messaging::adapters::Kind>,
    /// Configuration file (or gateway manifest) to load.
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Validate the configuration and exit without serving.
    #[arg(long, visible_alias = "check")]
    check_config: bool,
    /// Audit saved session working directories without launching a backend.
    #[arg(long, conflicts_with_all = ["check_config", "check_startup", "serve", "no_images", "prompt"])]
    check_session_paths: bool,
    /// Check local startup prerequisites without starting adapters or connectors.
    #[arg(long, conflicts_with_all = ["check_config", "serve", "no_images", "prompt"])]
    check_startup: bool,
    /// Serve the configured connectors and Private Workspace until stopped.
    #[arg(long)]
    serve: bool,
    /// Disable image rendering in the interactive console.
    #[arg(long)]
    no_images: bool,
    /// One-shot prompt to send to the configured agent, then exit.
    #[arg(trailing_var_arg = true)]
    prompt: Vec<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Install a system or user service definition.
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    #[cfg(unix)]
    /// Set up and manage the Private Workspace.
    Workspace {
        #[command(subcommand)]
        command: WorkspaceCommand,
    },
}

#[cfg(unix)]
#[derive(Subcommand)]
enum WorkspaceCommand {
    /// Configure a stopped Workspace without signing in to the browser.
    Configure {
        /// Workspace agent ID (the standalone setup creates "local").
        #[arg(long, default_value = "local", global = true)]
        agent: String,
        #[command(subcommand)]
        command: SetupEdit,
    },
    /// Create a standalone local Workspace and start a user service.
    Setup {
        /// Absolute Workspace state root (not a project); choose a nonexistent path for first setup or reuse an existing complete setup.
        #[arg(long)]
        directory: Option<PathBuf>,
        /// Agent backend to configure (omit to reuse the saved backend on an existing setup).
        #[arg(long, value_enum)]
        backend: Option<soulsteads_messaging::workspace::setup::Backend>,
        /// Existing owner-reviewed Harness TOML (for --backend soulsteads).
        #[arg(long)]
        harness_config: Option<PathBuf>,
        /// Existing private Harness state directory (for --backend soulsteads).
        #[arg(long)]
        harness_home: Option<PathBuf>,
        /// Loopback port for the Workspace (default 8787 on fresh setup; otherwise reuse saved port).
        #[arg(long)]
        port: Option<u16>,
        /// Offer an existing owned, reviewed working directory in web setup (non-Harness backends).
        #[arg(long, conflicts_with = "setup_only")]
        agent_directory: Option<PathBuf>,
        /// Prepare an authenticated empty Workspace without requiring an installed backend.
        #[arg(long, requires = "prepare", conflicts_with_all = ["backend", "complete", "harness_config", "harness_home"])]
        setup_only: bool,
        /// Complete an existing setup-only Workspace after installing and reviewing a backend.
        #[arg(long, requires_all = ["prepare", "backend"], conflicts_with = "setup_only")]
        complete: bool,
        /// Create the Workspace without starting a listener or service.
        #[arg(long, conflicts_with = "foreground")]
        prepare: bool,
        /// Run the Workspace in this terminal instead of a user service.
        #[arg(long, conflicts_with = "prepare")]
        foreground: bool,
        /// Never open a desktop browser; print the Workspace URL for manual use.
        #[arg(long)]
        no_browser: bool,
    },
    /// Inspect saved connector requirements without exposing tokens or starting clients.
    Connectors {
        /// Emit structured, non-secret setup metadata.
        #[arg(long)]
        json: bool,
        /// Include live transport observations using a private Workspace key on non-terminal stdin.
        #[arg(long)]
        access_key_stdin: bool,
    },
    /// Check a saved Telegram credential and webhook state without starting a consumer.
    TestTelegram {
        /// Gateway agent ID whose saved Telegram credential to check.
        #[arg(long)]
        agent: String,
        /// Emit structured, non-secret status as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Apply the host-saved token to the same running Telegram bot.
    ApplyTelegram {
        /// Gateway agent ID whose saved Telegram token to apply.
        #[arg(long)]
        agent: String,
        /// Read the Workspace access key from private non-terminal input.
        #[arg(long, required = true)]
        access_key_stdin: bool,
    },
    /// Validate and apply a new token for the same enrolled Telegram bot.
    RotateTelegram {
        /// Gateway agent ID whose Telegram token to rotate.
        #[arg(long)]
        agent: String,
        /// Read a private JSON object containing accessKey and token on non-terminal stdin.
        #[arg(long, required = true)]
        credentials_stdin: bool,
    },
    /// Issue or reissue a one-time browser-owner enrollment code while stopped.
    IssueEnrollment {
        /// Existing absolute privateWorkspace.directory (owned by you, mode 0700).
        #[arg(long)]
        directory: PathBuf,
    },
    /// Generate a private browser access key while the gateway is stopped.
    IssueKey {
        /// Existing absolute privateWorkspace.directory (owned by you, mode 0700).
        #[arg(long)]
        directory: PathBuf,
        /// Replace the existing key instead of failing if one exists.
        #[arg(long)]
        rotate: bool,
    },
}

#[cfg(unix)]
#[derive(Subcommand)]
enum SetupEdit {
    /// Guided local terminal for reviewed backend, endpoint, directory and chat setup.
    Wizard,
    /// Complete empty Workspace setup with a dedicated native Harness profile.
    /// Set the reviewed HARNESS_BASE_URL in the host environment; optional key
    /// is an explicit HARNESS_API_KEY reference, never a command argument.
    NativeHarness {
        #[arg(long, value_parser = ["openai-compat", "openai-responses"])]
        protocol: String,
        #[arg(long)]
        model: String,
        #[arg(long)]
        use_host_key: bool,
        /// Omit to keep the saved port; an explicit mismatch is refused.
        #[arg(long)]
        port: Option<u16>,
    },
    /// Correct a dedicated generated Harness model while stopped; same host-approved endpoint,
    /// new private profile and new chat. Never supply a raw key.
    Model {
        /// Provider protocol supported by the existing host-approved model endpoint.
        #[arg(long, value_parser = ["openai-compat", "openai-responses"])]
        protocol: String,
        /// Exact model ID; the provider is not contacted during setup.
        #[arg(long)]
        model: String,
        /// Explicitly use the privately supplied host HARNESS_API_KEY reference.
        #[arg(long, conflicts_with = "no_key")]
        host_key: bool,
        /// Explicitly use no model API key (Chat Completions only).
        #[arg(long)]
        no_key: bool,
        /// Confirm replacing the private profile and starting a new chat after restart.
        #[arg(long)]
        confirm: bool,
    },
    /// Show saved readiness, backend launcher and endpoint-preset choices (no live connection check).
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Explicitly test the saved, disabled connector credential's identity (no consumer or delivery).
    Test {
        connector: String,
        #[arg(long)]
        json: bool,
    },
    /// Change connector settings and optionally enroll host-managed credentials.
    Connector {
        /// Connector name: telegram, matrix, mattermost, slack, discord, whatsapp, or web.
        connector: String,
        /// Enable the connector while saving its setup.
        #[arg(long, conflicts_with = "disable")]
        enable: bool,
        /// Disable the connector.
        #[arg(long)]
        disable: bool,
        /// Replace its allowed users with this explicit list (repeat for more users).
        #[arg(long)]
        allow_user: Vec<String>,
        /// Read advanced typed fields and host credentials/URLs as one private JSON object from stdin.
        #[arg(long)]
        details_stdin: bool,
        /// Guided local terminal prompts (credentials are not echoed).
        #[arg(long, conflicts_with_all = ["enable", "disable", "allow_user", "details_stdin"])]
        interactive: bool,
    },
    /// Select an installed backend, optionally setting defaults for new sessions.
    Backend {
        backend: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        reasoning_effort: Option<String>,
    },
    /// Set the local message interval for this agent (0 disables only the interval).
    Cooldown {
        /// Whole seconds, 0 through 600. Restart Messaging to apply.
        #[arg(long)]
        seconds: u64,
    },
    /// Select a reviewed agent working directory or enroll a local host-approved choice.
    Directory {
        /// An existing choice label, a new label with --path, or @default.
        choice: String,
        /// Enroll an existing canonical directory owned by the service user or root.
        #[arg(long)]
        path: Option<PathBuf>,
        /// Separate reviewed working directory for an enrolled agent profile.
        #[arg(long, requires = "path")]
        working_directory: Option<PathBuf>,
        /// Confirm use of a directory whose type cannot be identified.
        #[arg(long)]
        confirm: bool,
    },
    /// Select an enrolled native Harness endpoint/model preset; no provider call is made.
    Endpoint {
        preset: String,
        /// Instead of selecting, enroll the preset from private JSON (baseUrl, model).
        /// Review the destination: future selection can send existing provider credentials and prompts there.
        #[arg(long)]
        enroll_stdin: bool,
    },
}

#[derive(Subcommand)]
enum ServiceCommand {
    #[command(
        about = "Install or preview a service definition. --config PATH overrides the scope default. --system requires --run-as USER.",
        group(ArgGroup::new("scope").required(true).args(["user", "system"]))
    )]
    Install {
        /// Install a per-user service.
        #[arg(long)]
        user: bool,
        /// Install a system-wide service (requires --run-as).
        #[arg(long)]
        system: bool,
        /// User account the system service runs as.
        #[arg(long, value_name = "USER")]
        run_as: Option<String>,
        /// Print the service definition without installing it.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum SettingsOperation {
    List,
    Validate,
    Get,
}

#[derive(Parser)]
#[command(
    about = "Inspect and validate local settings",
    disable_help_subcommand = true
)]
struct SettingsArguments {
    /// Settings operation: list, validate, or get.
    #[arg(long, value_enum, required = true, num_args = 0..=1)]
    settings: Option<SettingsOperation>,
    /// Configuration file to inspect (defaults to soulsteads-messaging.json).
    #[arg(long)]
    config: Option<PathBuf>,
    /// Emit JSON output.
    #[arg(long)]
    json: bool,
    /// JSON Pointer of the setting to read (required with get).
    #[arg(value_name = "JSON_POINTER", required_if_eq("settings", "get"))]
    path: Option<String>,
}

fn settings_requested(args: &[OsString]) -> bool {
    let marker = args
        .iter()
        .skip(1)
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--settings" || arg.as_encoded_bytes().starts_with(b"--settings="));
    // The legacy trailing prompt can contain option-shaped words. The MCP
    // proxy has no prompt, so a mixed invocation always reaches Settings.
    marker
        && (args.get(1).is_some_and(|arg| arg == "--mcp-sse-proxy")
            || Arguments::try_parse_from(args).is_err())
}

fn run_settings(args: Vec<OsString>) -> Result<()> {
    const USAGE: &str = "settings_usage: Use --settings list, validate, or get JSON_POINTER with optional --config FILE and --json.";
    let arguments = match SettingsArguments::try_parse_from(args) {
        Ok(arguments) => arguments,
        Err(error) if error.kind() == clap::error::ErrorKind::DisplayHelp => error.exit(),
        Err(_) => bail!(USAGE),
    };
    let Some(operation) = arguments.settings else {
        bail!(USAGE);
    };
    if arguments.path.is_some() && !matches!(operation, SettingsOperation::Get) {
        bail!("settings_usage: A JSON Pointer is accepted only with --settings get.");
    }
    let cwd = std::env::current_dir()
        .map_err(|_| anyhow::anyhow!("config_read: Cannot determine the current directory."))?;
    let ambient = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    let settings =
        soulsteads_messaging::settings::Settings::load(&cwd, arguments.config.as_deref(), ambient)?;
    match operation {
        SettingsOperation::List => {
            let entries = settings.list();
            if arguments.json {
                println!("{}", serde_json::json!({ "settings": entries }));
            } else {
                for entry in entries {
                    println!("{}\t{}", entry.path, entry.source.as_str());
                }
            }
        }
        SettingsOperation::Get => {
            let entry = settings.get(arguments.path.as_deref().unwrap_or_default())?;
            if arguments.json {
                println!("{}", serde_json::json!(entry));
            } else {
                println!("{}\t{}", entry.path, entry.source.as_str());
            }
        }
        SettingsOperation::Validate => {
            settings.validate()?;
            if arguments.json {
                println!(r#"{{"valid":true}}"#);
            } else {
                println!("Local settings validation passed.");
            }
        }
    }
    Ok(())
}

fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    if settings_requested(&args) {
        if let Err(error) = run_settings(args) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    run_bridge();
}

/// The console has already printed the specific diagnostic.
#[derive(Debug)]
struct OneShotRejected;

impl std::fmt::Display for OneShotRejected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("one-shot request failed")
    }
}

impl std::error::Error for OneShotRejected {}

/// Workspace configuration has already printed a specific safe diagnostic.
#[derive(Debug)]
struct WorkspaceConfigurationFailed;

impl std::fmt::Display for WorkspaceConfigurationFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Workspace configuration not saved")
    }
}

impl std::error::Error for WorkspaceConfigurationFailed {}

#[tokio::main]
async fn run_bridge() {
    if let Err(error) = start().await {
        // Present only explicit CLI usage errors and allowlisted local diagnostics.
        if let Some(usage) = error.downcast_ref::<clap::Error>() {
            usage.exit();
        }
        if let Some(failure) = error.downcast_ref::<Failure>() {
            eprintln!("{failure}");
        } else if let Some(diagnostic) = error.downcast_ref::<config::Diagnostic>() {
            eprintln!("{diagnostic}");
        } else if !error.is::<OneShotRejected>()
            && !error.is::<SavedSessionAuditFailed>()
            && !error.is::<WorkspaceConfigurationFailed>()
        {
            eprintln!("Chat bridge failed; verify local configuration and connector availability.");
        }
        std::process::exit(1);
    }
}

async fn start() -> Result<()> {
    if soulsteads_messaging::adapters::serve_mcp_transport_if_requested().await? {
        return Ok(());
    }
    let arguments = Arguments::parse();
    if let Some(command) = arguments.command {
        if arguments.acp_adapter.is_some()
            || arguments.check_config
            || arguments.check_session_paths
            || arguments.check_startup
            || arguments.serve
            || arguments.no_images
            || !arguments.prompt.is_empty()
        {
            bail!("administrative commands cannot be combined with gateway execution options");
        }
        return run_command(command, arguments.config).await;
    }
    if let Some(adapter) = arguments.acp_adapter {
        return adapter.serve().await;
    }
    let cwd = std::env::current_dir().startup(Phase::Configuration, "working-directory")?;
    let environment = config::project_environment(&cwd, std::env::vars().collect())
        .startup(Phase::Configuration, "environment")?;
    let mut configuration =
        if arguments.check_config || arguments.check_startup || arguments.check_session_paths {
            config::load_for_check(&cwd, arguments.config.as_deref(), &environment).map_err(
                |error| {
                    if arguments.check_config || arguments.check_session_paths {
                        error
                    } else {
                        Failure::new(Phase::Configuration, "load-or-resolve").into()
                    }
                },
            )?
        } else {
            config::Loader::default()
                .load(&cwd, arguments.config.as_deref(), &environment)
                .startup(Phase::Configuration, "load-or-resolve")?
        };
    if arguments.check_session_paths {
        return check_saved_session_paths(configuration, &environment).map_err(|error| {
            if !error.is::<SavedSessionAuditFailed>() {
                eprintln!("Saved session path audit could not load configuration.");
            }
            SavedSessionAuditFailed.into()
        });
    }
    if configuration.get("agents").is_some() {
        if !arguments.serve && !arguments.check_config && !arguments.check_startup
            || !arguments.prompt.is_empty()
            || arguments.no_images
        {
            bail!(
                "Gateway manifests require --serve, --check-config or --check-startup without CLI prompt options"
            );
        }
        let explicit_path = arguments.config.as_ref().map(|path| cwd.join(path));
        return start_gateway(
            configuration,
            &environment,
            arguments.check_config,
            arguments.check_startup,
            explicit_path.as_deref(),
        )
        .await;
    }
    if configuration.get("privateWorkspace").is_some() {
        bail!("privateWorkspace requires a multi-agent gateway manifest");
    }
    config::apply_runtime_overrides(&mut configuration, &environment)
        .startup(Phase::Configuration, "runtime-overrides")?;
    if arguments.serve || arguments.check_config || arguments.check_startup {
        config::reject_legacy_web(&configuration)
            .inspect_err(|error| eprintln!("Configuration: {error}"))
            .startup(Phase::Configuration, "legacy-web-retired")?;
    }
    // Validate even for --check-config, before connecting any chat service.
    config::validate_connector_access(&configuration, &environment)
        .inspect_err(|error| {
            if arguments.check_config {
                eprintln!("Connector access configuration: {error}");
            }
        })
        .startup(Phase::Configuration, "connector-access")?;
    let home = environment
        .get("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.clone());
    if (arguments.check_config || arguments.check_startup || arguments.serve)
        && boolean(&configuration["discord"], "enabled")
    {
        config::discord_bot_token(&environment).map_err(|error| {
            eprintln!("Connector credential configuration: {error}");
            error
        })?;
    }
    let sessions = environment
        .get("SESSION_BASE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cache/soulsteads-messaging/sessions"));
    let bridge = Arc::new(
        Bridge::new(configuration.clone(), environment.clone(), sessions).map_err(|error| {
            if error.is::<config::Diagnostic>() {
                error
            } else {
                Failure::new(Phase::State, "bridge-initialization").into()
            }
        })?,
    );
    if arguments.check_config {
        verify_backend_executable(&bridge, None)?;
        println!("Configuration loaded successfully; no connectors started.");
        return Ok(());
    }
    if arguments.check_startup {
        verify_local_startup(&bridge, false, None).await?;
        print_startup_checked();
        return Ok(());
    }
    bridge
        .prepare_agent_tools()
        .await
        .startup(Phase::Adapter, "tool-preparation")?;
    if !arguments.serve {
        let console = Console::new(!arguments.no_images);
        if !arguments.prompt.is_empty() {
            let event = Event::web("cli", &arguments.prompt.join(" "));
            let result = bridge.handle(event.clone(), &console).await;
            let rejected = console.rejected();
            console.finish(&bridge.working_directory(&event)).await;
            let shutdown = bridge.shutdown().await;
            result?;
            shutdown?;
            if rejected {
                return Err(OneShotRejected.into());
            }
            return Ok(());
        } else {
            let mut lines = BufReader::new(tokio::io::stdin()).lines();
            println!("Soulsteads Messaging chat; /quit exits.");
            loop {
                let line =
                    tokio::select! {line=lines.next_line()=>line?,_=tokio::signal::ctrl_c()=>None};
                let Some(line) = line else {
                    break;
                };
                if matches!(line.trim(), "/quit" | "/exit") {
                    break;
                }
                let mut event = Event::web("cli", &line);
                event.platform = "cli".into();
                let _ = bridge.handle(event.clone(), &console).await;
                console.finish(&bridge.working_directory(&event)).await;
            }
        }
        return bridge.shutdown().await;
    }
    serve_agents(
        &[ServiceAgent {
            id: "standalone".into(),
            bridge,
            socket_credentials: GatewaySocketCredentials::default(),
            #[cfg(feature = "platform-sdks")]
            matrix_storage: environment
                .get("MATRIX_STORAGE_PATH")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".local/share/opencode-matrix-bot")),
            #[cfg(feature = "platform-sdks")]
            gateway_state: None,
        }],
        false,
        None,
    )
    .await
}

#[derive(Debug)]
struct SavedSessionAuditFailed;

impl std::fmt::Display for SavedSessionAuditFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Saved session path audit failed")
    }
}
impl std::error::Error for SavedSessionAuditFailed {}

fn check_saved_session_paths(
    mut configuration: serde_json::Value,
    environment: &BTreeMap<String, String>,
) -> Result<()> {
    use soulsteads_messaging::{gateway::Gateway, store::Store};
    let stores = if configuration.get("agents").is_some() {
        let gateway = Gateway::load(configuration, environment)
            .map_err(|_| SavedSessionAuditFailed)
            .inspect_err(|_| {
                eprintln!("Saved session path audit: invalid gateway configuration")
            })?;
        gateway
            .agents
            .into_iter()
            .map(|agent| {
                let private = gateway
                    .workspace
                    .as_ref()
                    .is_some_and(|workspace| workspace.includes(&agent.id));
                (agent.id, agent.state.join("sessions.json"), private)
            })
            .collect::<Vec<_>>()
    } else {
        config::apply_runtime_overrides(&mut configuration, environment)?;
        let path = string(&configuration, "sessionStorePath");
        if path.is_empty() || configuration.get("privateWorkspace").is_some() {
            eprintln!("Saved session path audit: invalid session-store configuration");
            return Err(SavedSessionAuditFailed.into());
        }
        vec![("bridge".to_owned(), PathBuf::from(path), false)]
    };

    let mut failed = false;
    for (label, path, private) in stores {
        let store = Store::new(path);
        let audit = if private {
            store.audit_private_working_directories()
        } else {
            store.audit_working_directories()
        };
        match audit {
            Ok(audit) => {
                let count = audit.issues.len();
                println!(
                    "{label}: {} saved session(s) checked; {count} working directory issue(s).",
                    audit.checked
                );
                for (entry, issue) in audit.issues.iter().take(20) {
                    eprintln!("{label}: sessions[{entry}].cwd: {issue}");
                }
                if count > 20 {
                    eprintln!(
                        "{label}: {} additional working directory issue(s).",
                        count - 20
                    );
                }
                failed |= count != 0;
            }
            Err(_) => {
                eprintln!("{label}: saved session store could not be read or validated.");
                failed = true;
            }
        }
    }
    if failed {
        return Err(SavedSessionAuditFailed.into());
    }
    println!("Saved session working directories passed; no connectors or backends started.");
    Ok(())
}

fn verify_backend_executable(bridge: &Bridge, agent: Option<&str>) -> Result<()> {
    if bridge.absolute_backend_is_unavailable(bridge.default_backend()) {
        // Only validated gateway IDs and fixed guidance leave this boundary.
        let agent = agent.map_or_else(String::new, |id| format!(" for agent {id}"));
        eprintln!(
            "Configured backend executable{agent} is unavailable; check the absolute command path in the agent's ACP configuration."
        );
        bail!("Configured backend executable is unavailable");
    }
    Ok(())
}

#[derive(Default)]
struct GatewaySocketCredentials {
    slack_bot: Option<String>,
    slack_app: Option<String>,
    discord_bot: Option<String>,
}

impl GatewaySocketCredentials {
    fn resolve(config: &mut serde_json::Value) -> Self {
        fn take(config: &mut serde_json::Value, platform: &str, field: &str) -> Option<String> {
            config[platform]
                .as_object_mut()?
                .remove(field)?
                .as_str()
                .map(str::to_owned)
        }
        Self {
            slack_bot: take(config, "slack", "botToken"),
            slack_app: take(config, "slack", "appToken"),
            discord_bot: take(config, "discord", "botToken"),
        }
    }
}

struct ServiceAgent {
    id: String,
    bridge: Arc<Bridge>,
    socket_credentials: GatewaySocketCredentials,
    #[cfg(feature = "platform-sdks")]
    matrix_storage: PathBuf,
    #[cfg(feature = "platform-sdks")]
    gateway_state: Option<PathBuf>,
}

#[cfg(unix)]
type WorkspaceEditor = soulsteads_messaging::workspace::ConfigurationEditor;
#[cfg(not(unix))]
type WorkspaceEditor = ();

type WorkspaceBinding = (
    soulsteads_messaging::workspace::Config,
    BTreeMap<String, Arc<Bridge>>,
    Option<WorkspaceEditor>,
);

async fn start_gateway(
    configuration: serde_json::Value,
    environment: &BTreeMap<String, String>,
    check_only: bool,
    startup_only: bool,
    manifest_path: Option<&Path>,
) -> Result<()> {
    use soulsteads_messaging::gateway::{Gateway, agent_environment};
    #[cfg(unix)]
    let initial = configuration
        .get("privateWorkspace")
        .map(|_| configuration.clone());
    #[cfg(not(unix))]
    let _ = manifest_path;
    let gateway = Gateway::load(configuration, environment)
        .inspect_err(|error| {
            if check_only {
                eprintln!("Gateway configuration: {error}");
            } else if let Some(hint) = error.downcast_ref::<config::LegacyWebRetired>() {
                eprintln!("Gateway configuration: {hint}");
            } else if error.to_string()
                == "Workspace socket path is too long; use a shorter privateWorkspace.directory"
            {
                eprintln!(
                    "Workspace socket path is too long; use a shorter privateWorkspace.directory"
                );
            }
        })
        .map_err(|error| {
            let category = if error.is::<config::LegacyWebRetired>() {
                "legacy-web-retired"
            } else {
                "gateway-manifest"
            };
            Failure::new(Phase::Configuration, category)
        })?;
    // Do not read or open service stores concurrently with an active gateway.
    // Configuration-only validation retains its existing lock-free behavior.
    let _lock = if check_only {
        None
    } else {
        Some(lock_gateway_state(&gateway.state)?)
    };
    // A stopped-host setup edit can win the gateway-state lock after this
    // startup read its manifest. Confirm the explicit Workspace snapshot
    // under the same lock before any editor, state or connector work.
    #[cfg(unix)]
    if !check_only
        && let (Some(initial), Some(path)) = (initial.as_ref(), manifest_path)
    {
        let cwd = std::env::current_dir().startup(Phase::Configuration, "manifest-changed")?;
        let current = config::load_for_check(&cwd, Some(path), environment)
            .startup(Phase::Configuration, "manifest-changed")?;
        if &current != initial {
            return Err(Failure::new(Phase::Configuration, "manifest-changed").into());
        }
    }
    #[cfg(unix)]
    if let Some(workspace) = &gateway.workspace {
        if check_only {
            workspace.check_login_readiness().map_err(|error| {
                eprintln!("Private workspace: {error}");
                error
            })?;
        }
        if startup_only {
            workspace
                .check_startup_login_readiness()
                .startup(Phase::Connector("workspace"), "login-verifier")?;
        }
    }
    #[cfg(unix)]
    let mut editor = None;
    #[cfg(not(unix))]
    let editor = None;
    #[cfg(unix)]
    if let Some(workspace) = &gateway.workspace
        && workspace.configuration_editor_enabled()?
    {
        let required = workspace.configuration_editor_required();
        if let Some(path) = manifest_path {
            let start_editor = || -> Result<Option<WorkspaceEditor>> {
                WorkspaceEditor::validate_manifest_path(path)?;
                if check_only || startup_only {
                    return Ok(None);
                }
                let initial = initial
                    .as_ref()
                    .context("Missing Workspace configuration")?;
                Ok(Some(WorkspaceEditor::open(
                    path,
                    workspace,
                    environment.clone(),
                    initial,
                )?))
            };
            match start_editor() {
                Ok(prepared) => editor = prepared,
                Err(error) if required => {
                    return Err(error.context(
                        "Cannot open the private gateway manifest for web configuration",
                    ));
                }
                Err(_) => eprintln!(
                    "Private Workspace configuration editing is unavailable: use an explicit owner-only gateway manifest in a separate owner-only directory."
                ),
            }
        } else if required {
            bail!("The Workspace configuration editor requires --config");
        }
    }
    #[cfg(feature = "agent-network")]
    let network = gateway
        .workspace
        .as_ref()
        .map(|workspace| {
            soulsteads_messaging::runtime::GatewayNetwork::build(
                workspace.agent_network(),
                &gateway.agents,
            )
        })
        .transpose()?
        .flatten();
    let env = agent_environment(environment);
    let mut agents = Vec::new();
    let mut workspace_agents = BTreeMap::new();
    for mut agent in gateway.agents {
        #[cfg(unix)]
        let guard_directory = gateway.workspace.as_ref().is_some_and(|workspace| {
            workspace.guards_working_directory(&agent.id, &agent.config)
        });
        let socket_credentials = GatewaySocketCredentials::resolve(&mut agent.config);
        #[allow(unused_mut)]
        let mut bridge = Bridge::new_for_gateway(
            agent.config,
            env.clone(),
            agent.state.join("sessions"),
            agent.home_link,
        )
        .map_err(|error| {
            if error.is::<config::Diagnostic>() {
                error
            } else {
                Failure::new(Phase::State, "bridge-initialization").into()
            }
        })?;
        #[cfg(unix)]
        if guard_directory {
            bridge.guard_workspace_directory();
        }
        if check_only {
            verify_backend_executable(&bridge, Some(&agent.id))?;
        }
        let private = gateway
            .workspace
            .as_ref()
            .is_some_and(|config| config.includes(&agent.id));
        #[cfg(unix)]
        if private {
            bridge
                .bind_workspace_state(&agent.state)
                .startup(Phase::State, "workspace-session-store")?;
        }
        #[cfg(feature = "agent-network")]
        if let Some(network) = &network {
            network.enroll(&agent.id, &mut bridge)?;
        }
        let bridge = Arc::new(bridge);
        #[cfg(feature = "agent-network")]
        if !check_only {
            if let Some(network) = &network {
                network.register(&agent.id, &bridge)?;
            }
        }
        if private {
            workspace_agents.insert(agent.id.clone(), bridge.clone());
        }
        agents.push(ServiceAgent {
            id: agent.id,
            bridge,
            socket_credentials,
            #[cfg(feature = "platform-sdks")]
            matrix_storage: agent.state.join("matrix"),
            #[cfg(feature = "platform-sdks")]
            gateway_state: Some(agent.state),
        });
    }
    if check_only {
        println!("Configuration loaded successfully; no connectors started.");
        return Ok(());
    }
    if startup_only {
        for agent in &agents {
            let has_workspace = workspace_agents
                .values()
                .any(|bridge| Arc::ptr_eq(bridge, &agent.bridge));
            verify_local_startup(
                &agent.bridge,
                has_workspace,
                Some(&agent.socket_credentials),
            )
            .await?;
        }
        print_startup_checked();
        return Ok(());
    }
    for agent in &agents {
        agent
            .bridge
            .prepare_agent_tools()
            .await
            .startup(Phase::Adapter, "tool-preparation")?;
    }
    serve_agents(
        &agents,
        true,
        gateway
            .workspace
            .map(|config| (config, workspace_agents, editor)),
    )
    .await
}

fn lock_gateway_state(path: &std::path::Path) -> Result<std::fs::File> {
    let lock = std::fs::File::open(path).startup(Phase::State, "gateway-open-failed")?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(Failure::new(Phase::State, "gateway-in-use").into())
        }
        Err(std::fs::TryLockError::Error(error)) => {
            Err(error).startup(Phase::State, "gateway-lock-failed")
        }
    }
}

async fn verify_local_startup(
    bridge: &Arc<Bridge>,
    has_workspace: bool,
    credentials: Option<&GatewaySocketCredentials>,
) -> Result<()> {
    validate_service_configuration(bridge)?;
    let mut has_connector = has_workspace;
    for platform in HTTP_CONNECTORS {
        has_connector |=
            connector_settings(bridge, platform, credentials, &ProviderOrigins::default())?
                .is_some();
    }
    #[cfg(feature = "platform-sdks")]
    {
        has_connector |= ["matrix", "whatsapp"]
            .into_iter()
            .any(|platform| boolean(&bridge.config[platform], "enabled"));
    }
    ensure_service_route(has_connector)?;
    bridge
        .check_startup_session_store()
        .startup(Phase::State, "session-store")?;
    bridge
        .check_startup_adapter()
        .startup(Phase::Adapter, "default-executable")?;
    bridge
        .prepare_agent_tools()
        .await
        .startup(Phase::Adapter, "tool-preparation")?;
    Ok(())
}

fn print_startup_checked() {
    println!("Local startup checks passed; no adapters, connector clients, or listeners started.");
}

type ServiceTask = futures_util::future::BoxFuture<'static, Result<()>>;

/// Only fixtures can override the production Slack and Discord origins.
#[derive(Default)]
struct ProviderOrigins {
    #[cfg(test)]
    fixture: Option<String>,
}

impl ProviderOrigins {
    fn socket_origin(&self, default: &str) -> String {
        #[cfg(test)]
        if let Some(origin) = &self.fixture {
            return origin.clone();
        }
        default.into()
    }
}

const HTTP_CONNECTORS: [&str; 4] = ["telegram", "mattermost", "slack", "discord"];

fn validate_service_configuration(bridge: &Bridge) -> Result<()> {
    config::validate_platform_sdk_support(&bridge.config)
        .startup(Phase::Configuration, "connector-unavailable-in-build")
}

// Resolve local prerequisites without creating an HTTP client or starting a consumer.
fn connector_settings(
    bridge: &Bridge,
    platform: &'static str,
    credentials: Option<&GatewaySocketCredentials>,
    origins: &ProviderOrigins,
) -> Result<Option<(String, String)>> {
    let configuration = &bridge.config;
    let environment = &bridge.env;
    if !boolean(&configuration[platform], "enabled") {
        return Ok(None);
    }
    let (base, token) = match platform {
        "telegram" => (
            origins.socket_origin("https://api.telegram.org"),
            string(&configuration[platform], "token").to_owned(),
        ),
        "mattermost" => (
            string(&configuration[platform], "url")
                .trim_end_matches('/')
                .to_owned(),
            string(&configuration[platform], "token").to_owned(),
        ),
        "slack" if credentials.is_some() => (
            origins.socket_origin("https://slack.com"),
            credentials
                .and_then(|keys| keys.slack_bot.clone())
                .unwrap_or_default(),
        ),
        "discord" if credentials.is_some() => (
            origins.socket_origin("https://discord.com"),
            credentials
                .and_then(|keys| keys.discord_bot.clone())
                .unwrap_or_default(),
        ),
        "slack" => {
            let missing = ["SLACK_BOT_TOKEN", "SLACK_APP_TOKEN"]
                .into_iter()
                .find(|key| {
                    environment
                        .get(*key)
                        .is_none_or(|token| token.trim().is_empty())
                });
            if let Some(key) = missing {
                // Skip Slack before any transport setup, without masking
                // the no-connector error when nothing else can start.
                eprintln!("Slack connector not started: {key} is missing");
                return Ok(None);
            }
            (
                origins.socket_origin("https://slack.com"),
                environment["SLACK_BOT_TOKEN"].clone(),
            )
        }
        _ => (
            origins.socket_origin("https://discord.com"),
            config::discord_bot_token(environment)?.to_owned(),
        ),
    };
    if token.is_empty() {
        return Err(Failure::new(Phase::Connector(platform), "missing-credentials").into());
    }
    Ok(Some((base, token)))
}

fn ensure_service_route(has_connector: bool) -> Result<()> {
    if !has_connector {
        return Err(Failure::new(Phase::Configuration, "no-connectors").into());
    }
    Ok(())
}

async fn prepare_agent_tasks(
    agent: &ServiceAgent,
    multi_agent: bool,
    has_workspace: bool,
    origins: &ProviderOrigins,
    receiver: tokio::sync::watch::Receiver<bool>,
    identities: &mut std::collections::BTreeSet<(String, String, String)>,
    connector_stops: &mut ConnectorStops,
    live_telegram: bool,
    telegram_controls: &mut BTreeMap<
        String,
        soulsteads_messaging::connectors::http::TelegramControl,
    >,
) -> Result<Vec<PreparedTask>> {
    let bridge = &agent.bridge;
    let configuration = &bridge.config;
    validate_service_configuration(bridge)?;
    let mut tasks: Vec<PreparedTask> = Vec::new();
    for platform in HTTP_CONNECTORS {
        let phase = Phase::Connector(platform);
        let Some((base, token)) = connector_settings(
            bridge,
            platform,
            multi_agent.then_some(&agent.socket_credentials),
            origins,
        )?
        else {
            continue;
        };
        let connector = Platform::new(platform, &base, &token, "", "");
        let bridge = bridge.clone();
        let (key, receiver) = connector_stops.register(&agent.id, platform)?;
        bridge.observe_connector(
            platform,
            soulsteads_messaging::runtime::ConnectorHealth::Starting,
        );
        if platform == "mattermost"
            && let Some(settings) = soulsteads_messaging::connectors::mattermost_native::Settings::read(
                configuration,
                &bridge.env,
            )?
        {
            anyhow::ensure!(
                !multi_agent,
                "Mattermost native controls require a dedicated single-agent service"
            );
            let connector = connector
                .identify()
                .await
                .startup(phase, "identity-check-failed")?;
            let native = soulsteads_messaging::connectors::mattermost_native::Listener::bind(
                settings,
                &connector,
                bridge.clone(),
            )
            .await
            .startup(phase, "native-callback-bind-failed")?;
            let stop = receiver.clone();
            tasks.push(PreparedTask::connector(key.clone(), stop.clone(), async move {
                native
                    .serve(stop)
                    .await
                    .startup(phase, "native-callback-receiver-failed")
            }));
            tasks.push(PreparedTask::connector(key, receiver.clone(), async move {
                connector
                    .run_identified(bridge, receiver)
                    .await
                    .startup(phase, "consumer-failed")
            }));
            continue;
        }

        if multi_agent {
            let connector = if platform == "slack" {
                connector.identify_gateway_slack().await
            } else {
                connector.identify().await
            }
            .startup(phase, "identity-check-failed")?;
            let scope = if platform == "slack" {
                connector.slack_team.clone()
            } else {
                url::Url::parse(&base)
                    .startup(phase, "endpoint-invalid")?
                    .origin()
                    .ascii_serialization()
            };
            if connector.bot.is_empty()
                || !identities.insert((platform.into(), scope, connector.bot.clone()))
            {
                return Err(Failure::new(phase, "identity-missing-or-duplicate").into());
            }
            if platform == "telegram"
                && live_telegram
                && soulsteads_messaging::connectors::http::telegram_control_supported(&bridge)?
            {
                let (control, requests) =
                    soulsteads_messaging::connectors::http::telegram_control_channel();
                anyhow::ensure!(
                    telegram_controls
                        .insert(agent.id.clone(), control)
                        .is_none(),
                    "Duplicate Telegram control binding"
                );
                tasks.push(PreparedTask::connector(key, receiver.clone(), async move {
                    connector
                        .run_identified_telegram_controlled(bridge, receiver, requests)
                        .await
                        .startup(phase, "consumer-failed")
                }));
            } else if platform == "slack" {
                let app = agent
                    .socket_credentials
                    .slack_app
                    .clone()
                    .context("Missing Slack app token")?;
                tasks.push(PreparedTask::connector(key, receiver.clone(), async move {
                    connector
                        .run_slack_with_app_token(bridge, receiver, app)
                        .await
                        .startup(phase, "consumer-failed")
                }));
            } else {
                tasks.push(PreparedTask::connector(key, receiver.clone(), async move {
                    connector
                        .run_identified(bridge, receiver)
                        .await
                        .startup(phase, "consumer-failed")
                }));
            }
        } else {
            tasks.push(PreparedTask::connector(key, receiver.clone(), async move {
                connector
                    .run(bridge, receiver)
                    .await
                    .startup(phase, "consumer-failed")
            }));
        }
    }
    #[cfg(feature = "platform-sdks")]
    for platform in ["matrix", "whatsapp"] {
        if !boolean(&configuration[platform], "enabled") {
            continue;
        }
        let bridge = bridge.clone();
        let (key, receiver) = connector_stops.register(&agent.id, platform)?;
        bridge.observe_connector(
            platform,
            soulsteads_messaging::runtime::ConnectorHealth::Starting,
        );
        let phase = Phase::Connector(platform);
        if platform == "matrix" {
            let client = soulsteads_messaging::connectors::matrix::connect(
                &configuration[platform],
                &agent.matrix_storage,
            )
            .await
            .startup(phase, "client-preparation-failed")?;
            if multi_agent {
                let user = client
                    .user_id()
                    .ok_or_else(|| Failure::new(phase, "identity-missing-or-duplicate"))?;
                if !identities.insert((platform.into(), String::new(), user.to_string())) {
                    return Err(Failure::new(phase, "identity-missing-or-duplicate").into());
                }
            }
            tasks.push(PreparedTask::connector(key, receiver.clone(), async move {
                soulsteads_messaging::connectors::matrix::run(client, bridge, receiver)
                    .await
                    .startup(phase, "consumer-failed")
            }));
        } else {
            let settings = &configuration[platform];
            if let Some(state) = &agent.gateway_state {
                let auth = soulsteads_messaging::gateway::whatsapp_state(state, true)?;
                anyhow::ensure!(
                    Path::new(string(settings, "authFolder")) == auth,
                    "WhatsApp gateway state does not match its agent binding"
                );
            }
            let bot = prepare_whatsapp(settings, bridge.clone(), origins)
                .await
                .startup(phase, "client-preparation-failed")?;
            tasks.push(PreparedTask::connector(key, receiver.clone(), async move {
                soulsteads_messaging::connectors::whatsapp::run_observed(bot, receiver, bridge)
                    .await
                    .startup(phase, "consumer-failed")
            }));
        }
    }
    ensure_service_route(!tasks.is_empty() || has_workspace)?;
    let mirror_bridge = bridge.clone();
    let mut mirror_shutdown = receiver.clone();
    tasks.push(PreparedTask::maintenance(async move {
        let mut poll = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                _=mirror_shutdown.changed()=>break,
                _=poll.tick()=>{mirror_bridge.poll_mirrors().await?;}
            }
        }
        Ok(())
    }));
    #[cfg(feature = "agent-network")]
    if configuration["agentMessaging"]["tools"]["reviewQueueDir"].is_string() {
        let review_bridge = bridge.clone();
        let mut review_shutdown = receiver.clone();
        tasks.push(PreparedTask::maintenance(async move {
            let mut poll = tokio::time::interval(Duration::from_secs(1));
            poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = review_shutdown.changed() => break,
                    _ = poll.tick() => {
                        tokio::select! {
                            _ = review_shutdown.changed() => break,
                            result = review_bridge.poll_agent_reviews() => result?,
                        }
                    }
                }
            }
            Ok(())
        }));
    }
    Ok(tasks)
}

#[cfg(feature = "platform-sdks")]
async fn prepare_whatsapp(
    settings: &serde_json::Value,
    bridge: Arc<Bridge>,
    _origins: &ProviderOrigins,
) -> Result<whatsapp_rust::bot::Bot> {
    use soulsteads_messaging::connectors::whatsapp;
    #[cfg(test)]
    if let Some(base) = &_origins.fixture {
        let base = base
            .strip_prefix("http://")
            .context("Missing fixture HTTP scheme")?;
        let transport = whatsapp_rust::transport::TokioWebSocketTransportFactory::new()
            .with_url(format!("ws://{base}/whatsapp"));
        return whatsapp::build_with_transport_and_version(
            settings,
            bridge,
            transport,
            (2, 3000, 0),
        )
        .await;
    }
    whatsapp::build(settings, bridge).await
}

async fn serve_agents(
    agents: &[ServiceAgent],
    multi_agent: bool,
    workspace: Option<WorkspaceBinding>,
) -> Result<()> {
    serve_agents_until(
        agents,
        multi_agent,
        workspace,
        ProviderOrigins::default(),
        shutdown_signal(),
    )
    .await
}

async fn serve_agents_until(
    agents: &[ServiceAgent],
    multi_agent: bool,
    workspace: Option<WorkspaceBinding>,
    origins: ProviderOrigins,
    stop: impl std::future::Future<Output = std::io::Result<()>>,
) -> Result<()> {
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let mut stop = std::pin::pin!(stop);
    let prepare = async {
        let mut pending = Vec::new();
        let mut connector_stops = ConnectorStops::default();
        let mut identities = std::collections::BTreeSet::new();
        let mut telegram_controls = BTreeMap::new();
        for agent in agents {
            let has_workspace = workspace.as_ref().is_some_and(|(_, bindings, _)| {
                bindings
                    .values()
                    .any(|bridge| Arc::ptr_eq(bridge, &agent.bridge))
            });
            let live_telegram = workspace.as_ref().is_some_and(|(config, _, editor)| {
                editor.is_some()
                    && config.includes(&agent.id)
                    && config.telegram_live_apply_enabled().unwrap_or(false)
            });
            pending.extend(
                prepare_agent_tasks(
                    agent,
                    multi_agent,
                    has_workspace,
                    &origins,
                    receiver.clone(),
                    &mut identities,
                    &mut connector_stops,
                    live_telegram,
                    &mut telegram_controls,
                )
                .await?,
            );
        }
        let mut workspace_task: Option<ServiceTask> = None;
        if let Some((config, bindings, editor)) = workspace {
            #[cfg(unix)]
            {
                let workspace = soulsteads_messaging::workspace::Workspace::bind(config, bindings)
                    .inspect_err(|error| {
                        // Retain existing operator hints without printing a backend error.
                        let hint = match error.to_string().as_str() {
                            "Issue a one-time owner enrollment code while the setup-only Workspace is stopped" =>
                                "Issue a one-time owner enrollment code while the setup-only Workspace is stopped",
                            "Missing workspace access key; run workspace issue-key --directory <privateWorkspace.directory> while stopped" =>
                                "Missing workspace access key; run workspace issue-key --directory <privateWorkspace.directory> while stopped",
                            "Invalid workspace access-key verifier" => "Invalid workspace access-key verifier",
                            "Unsafe or oversized journal" => "Unsafe or oversized journal",
                            "Journal directory is already in use" => "Journal directory is already in use; stop the existing Workspace service before restarting",
                            "Workspace socket address is already in use" => "Workspace socket address is already in use. Stop the previous service. If it crashed, a trusted host operator must verify the existing entry is an owned stale socket with no listener before moving it aside. Messaging does not replace existing filesystem entries.",
                            _ => "unable to prepare local bindings",
                        };
                        eprintln!("Private workspace: {hint}");
                    })
                    .startup(Phase::Connector("workspace"), "bind-failed")?;
                let workspace = if let Some(editor) = editor {
                    workspace
                        .with_configuration_editor(editor)
                        .with_telegram_controls(telegram_controls)
                } else {
                    workspace
                };
                let receiver = receiver.clone();
                workspace_task = Some(Box::pin(async move {
                    workspace
                        .serve(receiver)
                        .await
                        .startup(Phase::Connector("workspace"), "consumer-failed")
                }));
            }
            #[cfg(not(unix))]
            {
                let _ = (config, bindings, editor);
                bail!("The private workspace requires Unix");
            }
        }
        Ok::<_, anyhow::Error>((pending, workspace_task, connector_stops))
    };
    // Register signal handlers before transport startup, and do not dispatch
    // any prompts until all bindings have been prepared successfully.
    let (pending, mut workspace_task, connector_stops) = tokio::select! {
        biased;
        result = &mut stop => return result.map_err(Into::into),
        result = prepare => result?,
    };
    let mut tasks = tokio::task::JoinSet::new();
    for task in pending {
        tasks.spawn(task.run());
    }
    let connectors = supervise(
        agents.iter().map(|agent| agent.bridge.as_ref()),
        &mut tasks,
        stop,
        Instant::now,
        workspace_task.is_some(),
        &connector_stops,
    );
    let result = tokio::select! {
        result = connectors => result,
        result = async {
            match workspace_task.as_mut() {
                Some(task) => task.await,
                None => std::future::pending().await,
            }
        } => {
            workspace_task = None;
            result
        }
    };
    connector_stops.stop_all();
    let _ = shutdown.send(true);
    let (drained, settled) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(5), async {
            while tasks.join_next().await.is_some() {}
        }),
        async {
            match workspace_task {
                Some(task) => task.await,
                None => Ok(()),
            }
        },
    );
    if drained.is_err() {
        tasks.shutdown().await;
    }
    // Attempt every bridge cleanup even when one backend reports an error.
    let cleanup =
        futures_util::future::join_all(agents.iter().map(|agent| agent.bridge.shutdown())).await;
    result
        .and(settled)
        .and(cleanup.into_iter().collect::<Result<()>>())
}

#[cfg(unix)]
fn default_workspace_manifest() -> Result<PathBuf> {
    Ok(std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .context("Set an absolute HOME or use --config PATH")?
        .join(".soulsteads/messaging/workspace/workspace.json"))
}

#[cfg(unix)]
fn setup_details() -> Result<serde_json::Map<String, serde_json::Value>> {
    use std::io::{IsTerminal, Read};
    anyhow::ensure!(
        !std::io::stdin().is_terminal(),
        "Pass private JSON using redirected input, not command arguments"
    );
    let mut input = String::new();
    std::io::stdin()
        .take(65537)
        .read_to_string(&mut input)
        .map_err(|_| anyhow::anyhow!("Invalid private JSON input"))?;
    anyhow::ensure!(input.len() <= 65536, "Private JSON input exceeds 64 KiB");
    soulsteads_messaging::workspace::parse_setup_details(&input)
}

#[cfg(unix)]
async fn configure_workspace_cli(
    agent: &str,
    command: SetupEdit,
    config: Option<PathBuf>,
) -> Result<()> {
    use serde_json::{Map, json};
    use soulsteads_messaging::workspace::{OfflineChange, configure_offline};
    let path = match config {
        Some(path) => std::env::current_dir()?.join(path),
        None => default_workspace_manifest()?,
    };
    if let SetupEdit::Wizard = command {
        return cli_setup::wizard(&path, agent).await;
    }
    if let SetupEdit::NativeHarness { protocol, model, use_host_key, port } = &command {
        cli_setup::complete_native_profile(&path, agent, protocol, model, *use_host_key, *port)?;
        println!("Saved dedicated native Harness profile. Owner state retained. Start Messaging separately; no provider was contacted.");
        return Ok(());
    }
    if let SetupEdit::Model { protocol, model, host_key, no_key, confirm } = &command {
        use soulsteads_messaging::workspace::ConfigurationEditor;
        anyhow::ensure!(*confirm, "Nothing saved. Review the existing generated profile, stop Messaging, then rerun with --confirm to replace it and start a new chat after restart.");
        anyhow::ensure!(*host_key ^ *no_key, "Choose exactly one of --host-key or --no-key. Raw model keys are never command arguments.");
        anyhow::ensure!(agent == "local", "Model correction is only available for the dedicated local generated Harness profile.");
        let (status, reviewed) = ConfigurationEditor::inspect_setup_revision(&path, std::env::vars().collect())
            .map_err(|_| anyhow::anyhow!("Check the saved owner-only Workspace manifest and environment"))?;
        if status["generatedModelReplacementSupported"] != true {
            let selected = status["agents"].as_array().into_iter().flatten().find(|row| row["id"].as_str() == Some(agent));
            if selected.is_some_and(|row| {
                let readiness=cli_setup::readiness(row);
                readiness["generatedModelConfigured"] == true && readiness["externalConnectorsEnabled"] == true
            }) { bail!("{}", cli_setup::HOST_MANAGED_MODEL_GUIDANCE); }
            bail!("Only a dedicated local generated Harness profile can be corrected through this command. Reviewed host profiles and presets stay host managed.");
        }
        cli_setup::replace_native_model(&path, agent, protocol, model, *host_key, reviewed)?;
        println!("{}", cli_setup::MODEL_REPLACEMENT_SAVED);
        return Ok(());
    }
    if let SetupEdit::Test { connector, json } = &command {
        use soulsteads_messaging::workspace::ConfigurationEditor;
        let setup = ConfigurationEditor::inspect_setup(&path, std::env::vars().collect())
            .map_err(|_| anyhow::anyhow!("Check the saved owner-only Workspace manifest"))?;
        let connector_setup = setup["agents"].as_array().into_iter().flatten()
            .find(|row| row["id"].as_str() == Some(agent))
            .and_then(|row| row["connectors"].as_array())
            .into_iter().flatten()
            .find(|row| row["id"].as_str() == Some(connector.as_str()))
            .context("Complete backend setup and choose a saved Workspace agent and connector first")?;
        anyhow::ensure!(connector_setup.get("unavailable").is_none(),
            "This connector is unavailable in the installed build.");
        anyhow::ensure!(connector != "web", "Private Workspace owner login is separate from chat connector credentials.");
        let result = if connector == "whatsapp" {
            serde_json::json!({"source":"saved_manifest","status":"pairing_required","readyToEnable":false,"consumerStarted":false})
        } else {
            ConfigurationEditor::test_saved_connector(&path, std::env::vars().collect(), agent, connector).await
                .map_err(|_| anyhow::anyhow!("Identity test unavailable or saved setup changed. Stage a disabled connector with its explicitly reviewed HTTPS or loopback server, then inspect current setup before retrying."))?
        };
        let status = result["status"]
            .as_str()
            .context("Unknown saved connector identity state")?;
        let (message, ready) = match status {
            "authenticated" => (
                "Saved credential authenticated. No consumer or message delivery was tested.",
                true,
            ),
            "bot_authenticated_app_pending" => (
                "Slack bot credential authenticated; app-level Socket Mode token remains pending live startup verification. No consumer or message delivery was tested.",
                true,
            ),
            "authenticated_webhook_conflict" => (
                "Telegram credential authenticated, but an existing webhook blocks polling. No webhook was changed.",
                false,
            ),
            "missing" => (
                "Saved credential is missing or its private reference is unresolved.",
                false,
            ),
            "not_verified" => (
                "Saved credential has not been verified for this setup.",
                false,
            ),
            "invalid_or_unreachable" => (
                "Saved credential could not authenticate or its reviewed identity endpoint was unreachable.",
                false,
            ),
            "pairing_required" => (
                "WhatsApp uses linked-device pairing, not a bot token. Complete host pairing after starting the connector.",
                false,
            ),
            _ => bail!("Unknown saved connector identity state"),
        };
        anyhow::ensure!(
            result["readyToEnable"].as_bool() == Some(ready) && result["consumerStarted"] == false,
            "Unknown saved connector identity state"
        );
        if *json {
            println!(
                "{}",
                serde_json::json!({"source":"saved_manifest","status":status,"readyToEnable":ready,"consumerStarted":false})
            );
        } else {
            println!("{message}");
        }
        anyhow::ensure!(
            ready,
            "Credential verification did not establish readiness to enable. No consumer was started."
        );
        return Ok(());
    }
    if let SetupEdit::Status { json } = command {
        let status = soulsteads_messaging::workspace::ConfigurationEditor::inspect_setup(
            &path,
            std::env::vars().collect(),
        )
        .map_err(|_| {
            anyhow::anyhow!("Check the saved owner-only Workspace manifest and environment")
        })?;
        if status["setupOnly"] == true {
            if json {
                println!(
                    "{}",
                    serde_json::json!({"source":"saved_manifest","setupOnly":true,"connectionVerified":false,"agent":null})
                );
            } else {
                println!(
                    "Workspace prepared for owner setup; no backend or chat connector is configured."
                );
                println!(
                    "Stop Messaging, then run workspace setup --prepare --complete --backend with the same directory and port."
                );
            }
            return Ok(());
        }
        let selected = status["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["id"].as_str() == Some(agent))
            .context("Choose a saved Workspace agent with --agent")?;
        let replacement_supported = agent == "local" && status["generatedModelReplacementSupported"] == true;
        if json {
            let mut view = serde_json::json!({"source":"saved_manifest","setupOnly":false,"connectionVerified":false,"agent":selected,"readiness":cli_setup::readiness(selected)});
            if replacement_supported {
                view["generatedModelReplacementSupported"] = true.into();
            }
            println!("{}", view);
        } else {
            println!(
                "Saved setup only; no running service, runtime sign-in, or provider connection checked."
            );
            println!("Agent: {agent}");
            println!(
                "Default backend: {}",
                selected["defaultBackend"]
                    .as_str()
                    .unwrap_or("unconfigured")
            );
            for line in cli_setup::first_reply_summary(selected) { println!("{line}"); }
            if replacement_supported {
                println!("Generated native model supports owner-confirmed correction while stopped: workspace configure model --help. New profile, same reviewed endpoint, old chat retained.");
            }
            if let Some(cooldown) = selected.get("messageCooldown") {
                if cooldown["hostManaged"] == true {
                    println!("Message cooldown: host managed");
                } else {
                    println!("Message cooldown: saved {} seconds (supported range 0–600; 0 disables only the local interval){}",
                        cooldown["value"],
                        if cooldown["savedOutsideRange"] == true { " (legacy setting retained)" } else { "" });
                }
            }
            for backend in selected["backends"].as_array().into_iter().flatten() {
                println!(
                    "  {}: {}",
                    backend["id"].as_str().unwrap_or_default(),
                    if backend["launcherAvailable"] == true {
                        "launcher available"
                    } else {
                        "launcher unavailable"
                    }
                );
                if let Some(profile) = backend.get("generatedNativeProfile") {
                    println!("    Generated native model: {} · {}; reviewed endpoint pinned (not shown); credential {}.",
                        profile["model"].as_str().unwrap_or("unavailable"),
                        profile["kind"].as_str().unwrap_or("unavailable"),
                        if profile["credentialConfigured"] == true {"configured, not shown"} else {"none"});
                }
                if let Some(catalog) = backend.get("endpointPresets") {
                    for preset in catalog["presets"].as_array().into_iter().flatten() {
                        let id = preset["id"].as_str().unwrap_or_default();
                        println!(
                            "    endpoint preset: {id}{}",
                            if catalog["selected"].as_str() == Some(id) {
                                " (selected)"
                            } else {
                                ""
                            }
                        );
                    }
                }
            }
            if let Some(directory) = selected.get("directory") {
                println!(
                    "Agent directory: {}",
                    directory["selected"].as_str().unwrap_or("host managed")
                );
                for choice in directory["choices"].as_array().into_iter().flatten() {
                    println!(
                        "  {}: {} ({})",
                        choice["id"].as_str().unwrap_or_default(),
                        choice["type"].as_str().unwrap_or_default(),
                        if choice["available"] == true {
                            "available"
                        } else {
                            "unavailable"
                        }
                    );
                }
            } else {
                println!(
                    "Agent directory: host managed; enroll an approved choice with workspace configure directory."
                );
            }
            for connector in selected["connectors"].as_array().into_iter().flatten() {
                let state = if connector.get("unavailable").is_some() {
                    "unavailable in this build"
                } else if connector["id"] == "web" {
                    "built in"
                } else if connector["enabledInConfig"] == true {
                    "enabled in saved config"
                } else {
                    "disabled in saved config"
                };
                println!(
                    "  {}: {state}; setup {}; {}",
                    connector["id"].as_str().unwrap_or_default(),
                    if connector["setupConfigured"] == true {
                        "configured"
                    } else {
                        "incomplete or unavailable"
                    },
                    cli_setup::credential_summary(connector)
                );
                for limit in connector["attachmentLimits"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    println!(
                        "    {}: saved {}; supported maximum {}{}",
                        limit["label"].as_str().unwrap_or("Attachment limit"),
                        limit["value"]
                            .as_u64()
                            .map(|value| value.to_string())
                            .unwrap_or_else(|| "unavailable".into()),
                        limit["max"].as_u64().unwrap_or(0),
                        if limit["savedOutsideRange"] == true {
                            " (saved value retained; runtime limits apply)"
                        } else {
                            ""
                        }
                    );
                }
            }
        }
        return Ok(());
    }
    let edit = match command {
        SetupEdit::Wizard | SetupEdit::NativeHarness { .. } | SetupEdit::Model { .. } | SetupEdit::Status { .. } | SetupEdit::Test { .. } => unreachable!("handled above"),
        SetupEdit::Connector {
            connector,
            enable,
            disable,
            allow_user,
            details_stdin,
            interactive,
        } => {
            let (mut values, mut details) = if interactive {
                let status = soulsteads_messaging::workspace::ConfigurationEditor::inspect_setup(
                    &path,
                    std::env::vars().collect(),
                )
                .map_err(|_| {
                    anyhow::anyhow!("Check the saved owner-only Workspace manifest and environment")
                })?;
                anyhow::ensure!(
                    status["setupOnly"] != true,
                    "Complete the setup-only Workspace first: stop Messaging, then run workspace setup --prepare --complete --backend with the same directory and port."
                );
                let agent_setup = status["agents"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|row| row["id"].as_str() == Some(agent))
                    .context("Choose a saved Workspace agent with --agent")?;
                let connector_setup = agent_setup["connectors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|row| row["id"].as_str() == Some(connector.as_str()))
                    .context("Choose a supported connector")?;
                anyhow::ensure!(
                    connector_setup.get("unavailable").is_none(),
                    "This connector is unavailable in the installed build."
                );
                anyhow::ensure!(
                    !connector_setup["setupRequirements"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|requirement| requirement["key"] == "allowedUsers"
                            && requirement["hostManaged"] == true),
                    "This connector has an explicit host allow-all policy. Change that policy on the host before setting a restricted user list."
                );
                cli_setup::interactive_connector(&connector)?
            } else {
                (Map::new(), Map::new())
            };
            if enable || disable {
                values.insert("enabled".into(), json!(enable));
            }
            if !allow_user.is_empty() {
                values.insert("allowedUsers".into(), json!(allow_user));
            }
            if details_stdin {
                for (key, value) in setup_details()? {
                    if matches!(
                        key.as_str(),
                        "token" | "accessToken" | "botToken" | "appToken" | "url" | "homeserver"
                    ) {
                        details.insert(key, value);
                    } else {
                        anyhow::ensure!(
                            !values.contains_key(&key),
                            "A setting was supplied both as a flag and private input"
                        );
                        values.insert(key, value);
                    }
                }
            }
            anyhow::ensure!(
                !values.is_empty() || !details.is_empty(),
                "Choose --enable, --disable, --allow-user, or --details-stdin"
            );
            if values.get("enabled").and_then(serde_json::Value::as_bool) == Some(true) { println!("{}", cli_setup::FIRST_REPLY_GUIDANCE); }
            OfflineChange::Connector {
                connector,
                values,
                details,
            }
        }
        SetupEdit::Backend {
            backend,
            model,
            reasoning_effort,
        } => {
            let mut values = Map::new();
            for (key, value) in [("model", model), ("reasoningEffort", reasoning_effort)] {
                if let Some(value) = value {
                    values.insert(key.into(), json!(value));
                }
            }
            OfflineChange::Backend { backend, values }
        }
        SetupEdit::Cooldown { seconds } => OfflineChange::Cooldown { seconds },
        SetupEdit::Directory {
            choice,
            path,
            working_directory,
            confirm,
        } => OfflineChange::Directory {
            choice,
            path,
            working_directory,
            confirmed: confirm,
        },
        SetupEdit::Endpoint {
            preset,
            enroll_stdin: true,
        } => OfflineChange::EnrollEndpoint {
            preset,
            details: setup_details()?,
        },
        SetupEdit::Endpoint {
            preset,
            enroll_stdin: false,
        } => OfflineChange::SelectEndpoint { preset },
    };
    configure_offline(&path, std::env::vars().collect(), agent, edit)?;
    println!(
        "Saved setup. Start or restart Messaging to activate it. No live provider or connector connection was tested."
    );
    Ok(())
}

async fn run_command(command: Command, config: Option<PathBuf>) -> Result<()> {
    match command {
        #[cfg(unix)]
        Command::Workspace {
            command: WorkspaceCommand::Configure { agent, command },
        } => configure_workspace_cli(&agent, command, config).await.map_err(|error| {
            eprintln!("Workspace configuration: {error}");
            WorkspaceConfigurationFailed.into()
        }),
        #[cfg(unix)]
        Command::Workspace {
            command:
                WorkspaceCommand::Setup {
                    directory,
                    backend,
                    harness_config,
                    harness_home,
                    port,
                    agent_directory,
                    setup_only,
                    complete,
                    prepare,
                    foreground,
                    no_browser,
                },
        } => {
            use soulsteads_messaging::workspace::setup::{self, Mode, Request};
            if config.is_some() {
                eprintln!("workspace setup takes --directory, not --config");
                bail!("Unexpected config option");
            }
            let mode = if prepare {
                Mode::Prepare
            } else if foreground {
                Mode::Foreground
            } else {
                Mode::Service
            };
            setup::run(Request {
                directory,
                backend,
                harness_config,
                harness_home,
                port,
                agent_directory,
                setup_only,
                complete,
                mode,
                no_browser,
            })
            .await
            .map_err(|error| {
                eprintln!("Workspace setup: {error}");
                error
            })
        }
        #[cfg(unix)]
        Command::Workspace {
            command:
                WorkspaceCommand::Connectors {
                    json,
                    access_key_stdin,
                },
        } => {
            let path = match config {
                Some(path) => std::env::current_dir()?.join(path),
                None => default_workspace_manifest()?,
            };
            let status = if access_key_stdin {
                use std::io::{IsTerminal, Read};
                anyhow::ensure!(!std::io::stdin().is_terminal(), "Supply the Workspace access key from private non-terminal input");
                let mut key = String::new();
                std::io::stdin().take(4097).read_to_string(&mut key)?;
                anyhow::ensure!(key.len()<=4096,"Invalid access key input");
                soulsteads_messaging::workspace::ConfigurationEditor::inspect_live_connectors(&path,std::env::vars().collect(),key.trim_end_matches(['\r','\n'])).await
            } else {
                soulsteads_messaging::workspace::ConfigurationEditor::inspect_connectors(&path,std::env::vars().collect())
            }.map_err(|_| {
                eprintln!("Connector setup: use a valid owner-only gateway manifest (0600) in a private directory (0700). Run --check-config for validation.");
                anyhow::anyhow!("Connector setup unavailable")
            })?;
            if json {
                println!("{status}");
            } else if status["setupOnly"] == true {
                println!("Workspace prepared for owner setup; no chat connectors configured. Complete local backend setup first.");
            } else {
                println!(
                    "{}",
                    if access_key_stdin {
                        "Saved setup and running transport status (message delivery is separate)."
                    } else {
                        "Saved connector configuration only (live connection not checked). Use --access-key-stdin with private input for live status."
                    }
                );
                for agent in status["agents"].as_array().into_iter().flatten() {
                    println!("Agent: {}", agent["id"].as_str().unwrap_or_default());
                    for connector in agent["connectors"].as_array().into_iter().flatten() {
                        println!(
                            "  {}: {}",
                            connector["id"].as_str().unwrap_or_default(),
                            if connector.get("unavailable").is_some() {
                                "unavailable"
                            } else if connector["id"] == "web" {
                                "built in"
                            } else if connector["enabledInConfig"] == true {
                                "enabled in saved configuration"
                            } else {
                                "disabled in saved configuration"
                            }
                        );
                        if connector.get("unavailable").is_none() {
                            println!(
                                "    Setup fields: {}; live: {}",
                                if connector["setupConfigured"] == true {
                                    "configured"
                                } else {
                                    "missing requirements"
                                },
                                connector["liveStatus"]["state"]
                                    .as_str()
                                    .unwrap_or("not_checked")
                            );
                        }
                        for requirement in connector["credentialRequirements"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .chain(
                                connector["setupRequirements"]
                                    .as_array()
                                    .into_iter()
                                    .flatten(),
                            )
                        {
                            println!(
                                "    {}: {}",
                                requirement["label"].as_str().unwrap_or_default(),
                                if requirement["configured"] == true {
                                    "configured"
                                } else {
                                    "missing"
                                }
                            );
                        }
                        println!(
                            "    {}",
                            connector["setupGuidance"].as_str().unwrap_or_default()
                        );
                    }
                }
            }
            Ok(())
        }
        #[cfg(unix)]
        Command::Workspace {
            command: WorkspaceCommand::IssueEnrollment { directory },
        } => {
            use std::io::IsTerminal;
            anyhow::ensure!(config.is_none(), "workspace issue-enrollment takes --directory, not --config");
            anyhow::ensure!(std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
                "Issue enrollment only in a private terminal");
            let code = soulsteads_messaging::workspace::issue_enrollment(&directory)?;
            println!("One-time enrollment code (valid for 30 minutes): {code}");
            println!("Start Messaging and enter the code in the private Workspace to create your owner account.");
            Ok(())
        }
        #[cfg(unix)]
        Command::Workspace {
            command: WorkspaceCommand::TestTelegram { agent, json },
        } => {
            let path = config.context("workspace test-telegram requires --config PATH")?;
            let path = std::env::current_dir()?.join(path);
            let status = soulsteads_messaging::workspace::ConfigurationEditor::test_saved_telegram(
                &path, std::env::vars().collect(), &agent,
            ).await.map_err(|_| anyhow::anyhow!("Telegram test unavailable; check the owner-only gateway manifest and agent selection."))?;
            use soulsteads_messaging::connectors::http::TelegramReadiness::*;
            if json {
                println!(
                    "{}",
                    serde_json::json!({"source":"saved_manifest","status":status,"consumerStarted":false})
                );
            } else {
                println!(
                    "{}",
                    match status {
                        MissingCredential => "Telegram bot token is missing.",
                        CredentialOrConnectionFailed =>
                            "Telegram credentials could not be verified or the API could not be reached.",
                        WebhookConflict =>
                            "Telegram token verified, but an existing webhook prevents polling. No webhook was changed.",
                        VerifiedForPolling =>
                            "Telegram credentials and polling mode verified. No consumer started; delivery not tested.",
                    }
                );
            }
            if status == VerifiedForPolling {
                Ok(())
            } else {
                bail!("Telegram readiness check not successful")
            }
        }
        #[cfg(unix)]
        Command::Workspace {
            command:
                WorkspaceCommand::ApplyTelegram {
                    agent,
                    access_key_stdin,
                },
        } => {
            use std::io::{IsTerminal, Read};
            let path = std::env::current_dir()?
                .join(config.context("workspace apply-telegram requires --config PATH")?);
            anyhow::ensure!(
                access_key_stdin && !std::io::stdin().is_terminal(),
                "Supply the Workspace access key from private standard input; do not put it in command arguments"
            );
            let mut key = String::new();
            std::io::stdin().take(4097).read_to_string(&mut key)?;
            anyhow::ensure!(key.len() <= 4096, "Invalid access key input");
            let status =
                soulsteads_messaging::workspace::ConfigurationEditor::apply_saved_telegram_cli(
                    &path,
                    std::env::vars().collect(),
                    &agent,
                    key.trim_end_matches(['\r', '\n']),
                )
                .await?;
            println!("{status}");
            if status["outcome"] == "starting" {
                Ok(())
            } else {
                bail!("Telegram live apply did not select a new generation")
            }
        }
        #[cfg(unix)]
        Command::Workspace {
            command:
                WorkspaceCommand::RotateTelegram {
                    agent,
                    credentials_stdin,
                },
        } => {
            use std::io::{IsTerminal, Read};
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Credentials {
                access_key: String,
                token: String,
            }
            anyhow::ensure!(
                credentials_stdin && !std::io::stdin().is_terminal(),
                "Supply accessKey and token in a private JSON object on non-terminal input"
            );
            let mut input = String::new();
            std::io::stdin().take(8193).read_to_string(&mut input)?;
            anyhow::ensure!(input.len() <= 8192, "Invalid credential input");
            let credentials: Credentials = serde_json::from_str(&input)
                .map_err(|_| anyhow::anyhow!("Invalid credential input"))?;
            let path = std::env::current_dir()?
                .join(config.context("workspace rotate-telegram requires --config PATH")?);
            let status = soulsteads_messaging::workspace::ConfigurationEditor::rotate_telegram_cli(
                &path,
                std::env::vars().collect(),
                &agent,
                &credentials.access_key,
                &credentials.token,
            )
            .await?;
            println!("{status}");
            if status["outcome"] == "starting" {
                Ok(())
            } else {
                bail!("Telegram credential rotation did not select a new generation")
            }
        }
        #[cfg(unix)]
        Command::Workspace {
            command: WorkspaceCommand::IssueKey { directory, rotate },
        } => {
            if config.is_some() {
                eprintln!("workspace issue-key takes --directory, not --config");
                bail!("Unexpected config option");
            }
            let key = soulsteads_messaging::workspace::issue_access_key(&directory, rotate)
                .map_err(|error| {
                    eprintln!("Workspace key: {error}");
                    error
                })?;
            println!("{key}");
            Ok(())
        }
        Command::Service {
            command:
                ServiceCommand::Install {
                    user,
                    system,
                    run_as,
                    dry_run,
                },
        } => {
            let scope = match (user, system) {
                (true, false) => soulsteads_messaging::service::Scope::User,
                (false, true) => soulsteads_messaging::service::Scope::System,
                _ => bail!("choose exactly one of --user or --system"),
            };
            let missing_argument = |message| {
                clap::Error::raw(clap::error::ErrorKind::MissingRequiredArgument, message)
            };
            let config = match config {
                Some(path) => path,
                None if system => PathBuf::from("/etc/soulsteads/messaging/bridge.json"),
                None => std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
                    .context("HOME must be absolute for the user service default")?
                    .join(".soulsteads/messaging/workspace/workspace.json"),
            };
            if system && run_as.is_none() {
                return Err(missing_argument("--system requires --run-as USER").into());
            }
            let message = soulsteads_messaging::service::install(
                soulsteads_messaging::service::InstallRequest {
                    scope,
                    run_as,
                    dry_run,
                    config,
                },
            )?;
            println!("{message}");
            Ok(())
        }
    }
}

async fn supervise<'a>(
    bridges: impl IntoIterator<Item = &'a Bridge>,
    tasks: &mut tokio::task::JoinSet<TaskOutcome>,
    stop: impl std::future::Future<Output = std::io::Result<()>>,
    sweep_time: impl Fn() -> Instant,
    has_workspace: bool,
    connector_stops: &ConnectorStops,
) -> Result<()> {
    let retention: Vec<_> = bridges
        .into_iter()
        .filter_map(|bridge| {
            let policy = SessionRetentionPolicy::from_environment(&bridge.env);
            soulsteads_messaging::gateway::PLATFORMS
                .iter()
                .any(|platform| {
                    boolean(&bridge.config[*platform], "enabled") && policy.is_enabled(platform)
                })
                .then_some((bridge, policy))
        })
        .collect();
    let mut sweep = (!retention.is_empty()).then(|| tokio::time::interval(Duration::from_secs(60)));
    tokio::pin!(stop);
    loop {
        tokio::select! {
            result=&mut stop=>break result.map_err(Into::into),
            _=async {
                match &mut sweep {
                    Some(sweep) => { sweep.tick().await; },
                    None => std::future::pending::<()>().await,
                }
            }=>{
                let now = sweep_time();
                for (bridge, policy) in &retention {
                    bridge.expire_with_policy(policy, now).await?;
                }
            },
            result=tasks.join_next(), if !has_workspace || !tasks.is_empty()=>{
                match result {
                    // Only a requested, successfully settled connector stop is nonterminal.
                    // Unexpected exits, task panics and failures retain existing service behavior.
                    Some(Ok(outcome)) if outcome.result.is_ok() && outcome.stop_requested_at_exit && outcome.connector.as_ref().is_some_and(|key| connector_stops.is_stopping(key)) => continue,
                    Some(Ok(outcome)) => break outcome.result,
                    Some(Err(error)) => break Err(error.into()),
                    None => break Ok(()),
                }
            },
        }
    }
}

async fn shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await
    }
}

#[cfg(test)]
#[path = "../tests/support/acp_fixture_path.rs"]
mod fixture_path;

#[cfg(test)]
mod retention_startup_tests {
    use super::*;
    use serde_json::{Value, json};
    use soulsteads_messaging::{runtime::Sink, store::Store};

    struct Recorder;
    #[async_trait::async_trait]
    impl Sink for Recorder {
        async fn emit(&self, _: Value) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn retention_policy_actual_startup_web_default_and_project_numeric_prefix() {
        for raw in [None, Some("0"), Some("-15"), Some("1minutes")] {
            let directory = tempfile::Builder::new()
                .prefix("retention-startup-")
                .tempdir()
                .unwrap();
            if let Some(raw) = raw {
                std::fs::write(
                    directory.path().join(".env"),
                    format!("SESSION_RETENTION_MINS={raw}\n"),
                )
                .unwrap();
            }
            let environment =
                config::project_environment(directory.path(), BTreeMap::new()).unwrap();
            let fixture = fixture_path::acp_fixture();
            let configuration = config::load(&json!({"rateLimitSeconds":0,"web":{"enabled":true},"sessionStorePath":directory.path().join("store.json"),"acp":{"command":fixture,"args":[]}}).to_string(), &environment).unwrap();
            let bridge = Bridge::new(
                configuration.clone(),
                environment.clone(),
                directory.path().join("sessions"),
            )
            .unwrap();
            bridge
                .handle(Event::web("startup", "hello"), &Recorder)
                .await
                .unwrap();
            let store = Store::new(directory.path().join("store.json"));
            let initial = store.get("web", "startup", "opencode").unwrap();
            assert!(initial.is_some());
            let mut tasks = tokio::task::JoinSet::new();
            tasks.spawn(std::future::pending());
            let stop = async {
                if raw != Some("1minutes") {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                } else {
                    let _ = tokio::time::timeout(Duration::from_secs(2), async {
                        while store.get("web", "startup", "opencode").unwrap().is_some() {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    })
                    .await;
                }
                Ok(())
            };
            let age = if raw != Some("1minutes") {
                31 * 60
            } else {
                120
            };
            let ticks = std::cell::Cell::new(0);
            supervise(
                [&bridge],
                &mut tasks,
                stop,
                || {
                    ticks.set(ticks.get() + 1);
                    Instant::now() + Duration::from_secs(age)
                },
                false,
                &ConnectorStops::default(),
            )
            .await
            .unwrap();
            let after = store.get("web", "startup", "opencode").unwrap();
            tasks.abort_all();
            bridge.shutdown().await.unwrap();
            assert_eq!(
                after.is_none(),
                raw == Some("1minutes"),
                "actual startup raw={raw:?}"
            );
            if raw != Some("1minutes") {
                assert_eq!(after, initial);
                assert_eq!(
                    ticks.get(),
                    0,
                    "all active platforms disabled: no sweep timer"
                );
            } else {
                assert!(ticks.get() > 0);
            }
        }
    }
}

#[cfg(all(test, unix))]
#[path = "service_socket_tests.rs"]
mod service_socket_tests;

#[cfg(all(test, unix, feature = "agent-network"))]
#[path = "workspace_network_tests.rs"]
mod workspace_network_tests;

#[cfg(all(test, unix))]
mod stopped_setup_snapshot_tests {
    use super::*;
    use serde_json::json;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[tokio::test]
    async fn startup_refuses_an_explicit_workspace_changed_after_its_initial_read() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        for path in [
            root.join("state"),
            root.join("state/local"),
            root.join("workspace"),
        ] {
            fs::create_dir(&path).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let launcher = root.join("fixture");
        fs::write(&launcher, "#!/bin/sh\nexit 91\n").unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
        let manifest = root.join("workspace.json");
        let initial = json!({
            "stateDir": root.join("state"),
            "agents": [{"id":"local","config":{"acp":{"defaultBackend":"codex",
                "backends":{"codex":{"command":launcher,"args":[]}}}}}],
            "privateWorkspace":{"directory":root.join("workspace"),"owner":"local-owner",
                "origin":"http://127.0.0.1:18787","browserLogin":true,"agents":["local"]}
        });
        soulsteads_messaging::workspace::issue_access_key(&root.join("workspace"), false).unwrap();
        let write = |value: &serde_json::Value| {
            fs::write(&manifest, serde_json::to_vec(value).unwrap()).unwrap();
            fs::set_permissions(&manifest, fs::Permissions::from_mode(0o600)).unwrap();
        };
        let environment = BTreeMap::from([("HOME".into(), root.to_string_lossy().into_owned())]);
        write(&initial);
        // Positive control reaches the actual offline startup path without
        // starting a provider, connector or listener.
        start_gateway(initial.clone(), &environment, false, true, Some(&manifest))
            .await
            .unwrap();
        let mut edited = initial.clone();
        edited["agents"][0]["config"]["botName"] = json!("edited-fixture");
        write(&edited);
        // Deterministic simulation of a stopped-host edit winning the state
        // lock after the startup reader loaded its initial snapshot.
        for startup_only in [false, true] {
            let error = start_gateway(
                initial.clone(),
                &environment,
                false,
                startup_only,
                Some(&manifest),
            )
            .await
            .expect_err("Startup admitted stale saved setup");
            assert!(error.to_string().contains("manifest-changed"));
        }
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&manifest).unwrap()).unwrap(),
            edited
        );
        // Fresh snapshot works, proving the edited manifest itself is valid.
        start_gateway(edited, &environment, false, true, Some(&manifest))
            .await
            .unwrap();
    }
}
