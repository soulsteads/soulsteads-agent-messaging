//! Read-only configuration navigation. Commands never launch or configure a backend.

use super::{Bridge, sessions::CHAT_BACKENDS};
use anyhow::Result;

const OPTIONS: [(&str, &str); 5] = [
    ("model", "Model defaults and reasoning effort"),
    ("endpoint", "Endpoint"),
    ("auth", "Sign-in or API key setup"),
    ("launcher", "Launcher and workspace"),
    ("status", "Configuration status"),
];

impl Bridge {
    pub(super) fn bridge_config_menu(
        &self,
        platform: &str,
        context: &str,
        args: &[&str],
    ) -> Result<String> {
        // Telegram registers the underscore spelling. Both spellings work on
        // text ingress; use the native spelling in the returned commands.
        let command = if platform == "telegram" { "/bridge_config" } else { "/bridge-config" };
        let selected = self.selected(platform, context)?;
        let selected = if CHAT_BACKENDS.contains(&selected.as_str()) {
            selected.as_str()
        } else {
            "unrecognized"
        };
        let status = |name: &str| match self.backend_switch_status(name) {
            Ok(()) => "launcher configured",
            Err(issue) => issue.status(),
        };

        let back = format!("Back: `{command}`");
        let text = match args {
            [] | ["status"] | ["list"] => {
                let mut rows = vec![
                    "**Messaging backend configuration**".to_owned(),
                    String::new(),
                    format!("Current backend: **{selected}**"),
                    String::new(),
                    "Choose a backend (send its command):".to_owned(),
                    String::new(),
                ];
                for name in CHAT_BACKENDS {
                    rows.push(format!("- **{name}**: {} — `{command} {name}`", status(name)));
                }
                rows.extend([
                    String::new(),
                    "Select a backend to see model, endpoint, sign-in, launcher and status options.".into(),
                    "Launcher status only. LLM/model and sign-in are not verified.".into(),
                ]);
                rows.join("\n")
            }
            [name] if CHAT_BACKENDS.contains(name) => {
                let mut rows = vec![
                    format!("**Configure {name}**"),
                    String::new(),
                    format!("{name}: {}", status(name)),
                    String::new(),
                    "Choose an option:".to_owned(),
                    String::new(),
                ];
                for (option, label) in OPTIONS {
                    rows.push(format!("- **{label}** — `{command} {name} {option}`"));
                }
                rows.push(String::new());
                if *name == "soulsteads" {
                    rows.push("Endpoint/model presets are edited in authenticated Private Workspace Configuration.".into());
                }
                rows.push("Read-only menu. Never paste keys in chat.".into());
                rows.push(String::new());
                rows.push(back);
                rows.join("\n")
            }
            [name, option] if CHAT_BACKENDS.contains(name)
                && OPTIONS.iter().any(|(key, _)| key == option) =>
            {
                let label = OPTIONS.iter().find(|(key, _)| key == option).unwrap().1;
                let guidance = match *option {
                    "status" => match self.backend_switch_status(name) {
                        Ok(()) => "Launcher configured. LLM/model, endpoint and authentication are not verified; no connection test was run.".to_owned(),
                        Err(issue) => format!("{}: {issue}", issue.status()),
                    },
                    "launcher" if *name == "pi" => "On the host, check the Pi executable for this agent. Configure `acp.backends.pi.env.PI_PATH` to an executable absolute path if Pi is not on the service PATH. Check the agent's configured workspace separately.".into(),
                    "launcher" if *name == "soulsteads" => "Install the native Harness on the host and configure `acp.backends.soulsteads.command` and `args` for its ACP launcher. The configured agent workspace must match the Harness workspace grant.".into(),
                    "launcher" if *name == "opencode" => "On the host, check `acp.backends.opencode.command`, `args` and the configured agent home. For legacy OpenCode configuration, check `acp.command` and `acp.args`.".into(),
                    "launcher" => format!("On the host, check `acp.backends.{name}.command`, `args` and the configured agent home."),
                    "auth" if *name == "pi" => "Sign in using Pi on the host under the agent's service account. For a custom provider, check the Pi profile's models.json key reference and explicit bridge environment mapping (`acp.backends.pi.env`). See Pi custom provider keys in the setup guide.".into(),
                    "auth" if *name == "codex" => "Run `codex login` under the configured agent's service account and Codex profile on the host. Confirm the profile has access to its selected model/provider.".into(),
                    "auth" if *name == "copilot" => "Use `copilot login` as the agent's service user on the host. GitHub CLI login alone is not Copilot authentication.".into(),
                    "auth" if *name == "soulsteads" => "Configure the model provider's credential on the Harness host and pass only the required environment reference in the backend configuration. Credentials remain host-managed.".into(),
                    "auth" => format!("Check {name}'s own sign-in or provider credentials as the agent's service user on the host. Messaging does not authenticate the backend."),
                    "model" | "endpoint" if *name == "soulsteads" => "In the authenticated Private Workspace chat, enter `/bridge-config soulsteads`. Choose an enrolled endpoint/model preset in Configuration and explicitly save it. If none is available, ask the host operator to enroll one. Existing sessions keep their original configuration.".into(),
                    "endpoint" if *name == "pi" => "Configure the custom provider in the Pi profile's models.json on the host (provider endpoint and models). Keep any required key as a scoped environment reference, not chat text.".into(),
                    "endpoint" => format!("Change the endpoint/provider in {name}'s own profile on the host, if that backend supports custom endpoints. Messaging cannot edit arbitrary provider URLs in chat."),
                    "model" => {
                        let mut guidance = if *name == "pi" {
                            "Check Pi's selected provider and model in its own profile on the host. For custom providers, check the model definitions in models.json.".to_owned()
                        } else {
                            format!("Configure default models in {name}'s own profile on the host.")
                        };
                        guidance.push_str(&format!(" To set Messaging defaults, enter `/bridge-config {name}` in authenticated Private Workspace, edit Model ID or Reasoning effort ID in the backend profile, then explicitly save and apply. These values are defaults, not verified provider choices."));
                        if selected == *name {
                            guidance.push_str(" To inspect models advertised by the current backend, send `/models`, then use `/model` to select one.");
                        } else {
                            guidance.push_str(&format!(" To inspect its session model choices, first explicitly switch with `/backend {name}`, then send `/models`."));
                        }
                        guidance
                    }
                    _ => unreachable!(),
                };
                format!("**{name} · {label}**\n\n{guidance}\n\nNever paste keys in chat.\n\nBack: `{command} {name}`")
            }
            _ => format!("Usage: {command} [backend] [model|endpoint|auth|launcher|status]. Send {command} to list backends. Do not send credentials in chat."),
        };
        Ok(text)
    }
}
