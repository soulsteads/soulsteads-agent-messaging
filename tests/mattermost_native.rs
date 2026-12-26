use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::ws::{Message, WebSocketUpgrade},
    routing::{get, post},
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{net::TcpListener, process::Command};

#[path = "support/native_model.rs"]
mod native_model;

const TEAM: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaa";
const CHANNEL: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbb";
const USER: &str = "cccccccccccccccccccccccccc";
const OTHER: &str = "dddddddddddddddddddddddddd";
const ROOT: &str = "eeeeeeeeeeeeeeeeeeeeeeeeee";
const SIBLING: &str = "ffffffffffffffffffffffffff";
const BOT: &str = "gggggggggggggggggggggggggg";
const POST: &str = "hhhhhhhhhhhhhhhhhhhhhhhhhh";
const HELP_TOKEN: &str = "examplehelptoken0000000001";
const MODEL_TOKEN: &str = "examplemodeltoken000000001";
const INGRESS: &str = "exampleprivateproxycredential000000000000000000";
const SLASH: &str = "/mattermost/native/slash";
const ACTION: &str = "/mattermost/native/action";

fn fixture_post(root: &str, id: &str) -> Value {
    json!({"event":"posted","data":{"channel_type":"O", "post":json!({
        "id":id,"channel_id":CHANNEL,"root_id":root,"user_id":USER,"message":"!oc /model"
    }).to_string()}})
}

fn requests(audit: &Path) -> Vec<Value> {
    std::fs::read_to_string(audit)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn slash_form<'a>(
    command: &'a str,
    token: &'a str,
    root: &'a str,
    trigger: &'a str,
) -> Vec<(&'a str, &'a str)> {
    vec![
        ("team_id", TEAM),
        ("channel_id", CHANNEL),
        ("user_id", USER),
        ("root_id", root),
        ("token", token),
        ("command", command),
        ("trigger_id", trigger),
        ("text", ""),
        ("response_url", "http://127.0.0.1:1/untrusted"),
    ]
}

fn slash(
    client: &Client,
    base: &str,
    token: &str,
    form: &[(&str, &str)],
) -> reqwest::RequestBuilder {
    client
        .post(format!("{base}{SLASH}"))
        .header("x-messaging-mattermost-key", INGRESS)
        .header("authorization", format!("Token {token}"))
        .form(form)
}

#[tokio::test]
async fn native_commands_and_model_dropdown_use_the_private_receiver_and_the_exact_thread()
-> Result<()> {
    exercise_receiver(true, SetOutcome::Applied).await
}

#[tokio::test]
async fn native_receiver_is_off_by_default_without_affecting_socket_chat() -> Result<()> {
    exercise_receiver(false, SetOutcome::Applied).await
}

#[tokio::test]
async fn native_model_failure_is_private_unconfirmed_and_not_retried() -> Result<()> {
    exercise_receiver(true, SetOutcome::Rejected).await
}

#[tokio::test]
async fn unconfirmed_model_change_refreshes_current_choice_without_a_second_write() -> Result<()> {
    exercise_receiver(true, SetOutcome::DifferentModel).await
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn native_exit_invalidates_mattermost_dropdown_and_reopen() -> Result<()> {
    exercise_receiver(true, SetOutcome::NativeClosed).await
}

#[test]
fn receiver_config_fails_closed_without_exposing_credentials() -> Result<()> {
    use soulsteads_messaging::connectors::mattermost_native::Settings;
    let mut settings = json!({"mattermost":{"enabled":true,"threadIsolation":true,"allowedChannels":[CHANNEL],"allowedUsers":[USER],"token":"fixturebot","nativeControls":{"listenPort":17432,"callbackBase":"https://private-fixture.example.test","teamId":TEAM}}});
    let mut env = std::collections::BTreeMap::from([
        ("MATTERMOST_NATIVE_PROXY_KEY".into(), INGRESS.into()),
        ("MATTERMOST_NATIVE_HELP_TOKEN".into(), HELP_TOKEN.into()),
        ("MATTERMOST_NATIVE_MODEL_TOKEN".into(), MODEL_TOKEN.into()),
    ]);
    assert!(Settings::read(&settings, &env)?.is_some());
    for test in [
        ("/mattermost/nativeControls/listenPort", json!(0)),
        (
            "/mattermost/nativeControls/callbackBase",
            json!("http://private-fixture.example.test"),
        ),
        (
            "/mattermost/nativeControls/callbackBase",
            json!("https://example.test/?key=fixture"),
        ),
        ("/mattermost/nativeControls/teamId", json!("team-name")),
        ("/mattermost/allowedUsers", json!([])),
        ("/mattermost/allowedChannels", json!(["channel-name"])),
        ("/mattermost/threadIsolation", json!(false)),
        ("/mattermost/enabled", json!(false)),
    ] {
        let mut invalid = settings.clone();
        *invalid.pointer_mut(test.0).unwrap() = test.1;
        assert!(Settings::read(&invalid, &env).is_err());
    }
    env.insert("MATTERMOST_NATIVE_MODEL_TOKEN".into(), HELP_TOKEN.into());
    let message = Settings::read(&settings, &env)
        .err()
        .context("reused credential was accepted")?
        .to_string();
    assert!(!message.contains(HELP_TOKEN));
    env.clear();
    assert!(Settings::read(&settings, &env).is_err());
    settings["mattermost"]
        .as_object_mut()
        .unwrap()
        .remove("nativeControls");
    assert!(Settings::read(&settings, &env)?.is_none());
    Ok(())
}

enum SetOutcome {
    Applied,
    Rejected,
    DifferentModel,
    NativeClosed,
}

async fn exercise_receiver(enabled: bool, outcome: SetOutcome) -> Result<()> {
    let reject = matches!(outcome, SetOutcome::Rejected);
    let native_closed = matches!(outcome, SetOutcome::NativeClosed);
    let config_id = if reject { "model" } else { "backend-model" };
    let root = tempfile::tempdir()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let provider = format!("http://{}", listener.local_addr()?);
    let (posts, mut posted) = tokio::sync::mpsc::unbounded_channel();
    let router = Router::new()
        .route(
            "/api/v4/users/me",
            get(|| async { Json(json!({"id":BOT,"username":"fixturebot"})) }),
        )
        .route(
            "/api/v4/websocket",
            get(move |socket: WebSocketUpgrade| async move {
                socket.on_upgrade(move |mut ws| async move {
                    if ws.recv().await.is_some() {
                        for (root, id) in [
                            (ROOT, "iiiiiiiiiiiiiiiiiiiiiiiiii"),
                            (SIBLING, "jjjjjjjjjjjjjjjjjjjjjjjjjj"),
                        ] {
                            if native_closed && root == SIBLING {
                                continue;
                            }
                            let _ = ws
                                .send(Message::Text(fixture_post(root, id).to_string().into()))
                                .await;
                        }
                        while ws.recv().await.is_some() {}
                    }
                })
            }),
        )
        .route(
            "/api/v4/posts",
            post(move |Json(body): Json<Value>| {
                let post = posts.clone();
                async move {
                    let _ = post.send(body);
                    Json(json!({"id":"kkkkkkkkkkkkkkkkkkkkkkkkkk"}))
                }
            }),
        );
    let platform = tokio::spawn(axum::serve(listener, router).into_future());
    let port = TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port();
    let audit = root.path().join("acp.jsonl");
    let config = root.path().join("bridge.json");
    let mut settings = json!({
        "trigger":"!oc", "rateLimitSeconds":0, "sessionStorePath":root.path().join("sessions.json"),
        "acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"agentHome":root.path(),"args":[],"env":{
            "ACP_FIXTURE_RPC_AUDIT":audit,
            "ACP_FIXTURE_PID_AUDIT":root.path().join("acp.pid"),
            "ACP_FIXTURE_CONFIG_OPTIONS":json!([{"id":config_id,"category":"model","currentValue":"one",
                "options":[{"name":"Fixture","options":[{"value":"one","name":"Model One"},{"value":"two","name":"Model Two"},{"value":"three","name":"Model Three"}]}]}]).to_string()}},
        "mattermost":{"enabled":true,"url":provider,"token":"synthetic-bot-token","allowedUsers":[USER,OTHER],
            "allowedChannels":[CHANNEL],"threadIsolation":true,"nativeControls":{
                "listenPort":port,"callbackBase":"https://private-fixture.example.test","teamId":TEAM
            }}
    });
    if !enabled {
        settings["mattermost"]
            .as_object_mut()
            .unwrap()
            .remove("nativeControls");
    }
    if reject {
        settings["acp"]["env"]["ACP_FIXTURE_REJECT_MODEL"] = json!("two");
    }
    if matches!(outcome, SetOutcome::DifferentModel) {
        settings["acp"]["env"]["ACP_FIXTURE_EFFECTIVE_MODEL"] = json!("three");
    }
    if native_closed {
        settings["acp"] = native_model::backend(root.path());
    }
    std::fs::write(&config, settings.to_string())?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
        .arg("--serve")
        .arg("--config")
        .arg(&config)
        .current_dir(root.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", root.path())
        .env("MATTERMOST_NATIVE_PROXY_KEY", INGRESS)
        .env("MATTERMOST_NATIVE_HELP_TOKEN", HELP_TOKEN)
        .env("MATTERMOST_NATIVE_MODEL_TOKEN", MODEL_TOKEN)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let base = format!("http://127.0.0.1:{port}");
    let client = Client::builder().timeout(Duration::from_secs(5)).build()?;
    let result: Result<()> = async {
        let mut threads = std::collections::BTreeSet::new();
        for _ in 0..if native_closed { 1 } else { 2 } {
            let reply = tokio::time::timeout(Duration::from_secs(5),posted.recv()).await?.context("socket reply missing")?;
            let label = if native_closed { "fake" } else { "Model One" };
            assert!(reply["message"].as_str().is_some_and(|text|text.contains(label)));
            threads.insert(reply["root_id"].as_str().unwrap().to_owned());
        }
        let expected: std::collections::BTreeSet<_> = if native_closed { vec![ROOT] } else { vec![ROOT, SIBLING] }.into_iter().map(str::to_owned).collect();
        assert_eq!(threads, expected);
        if !enabled {
            assert!(tokio::net::TcpStream::connect(("127.0.0.1",port)).await.is_err());
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        if !native_closed
        {
            let pid: u32 = std::fs::read_to_string(root.path().join("acp.pid"))?.parse()?;
            let environ = std::fs::read(format!("/proc/{pid}/environ"))?;
            assert!(environ.split(|b| *b == 0).all(|entry| !entry.starts_with(b"MATTERMOST_NATIVE_")), "receiver credentials were inherited by the ACP fixture");
        }
        let help = slash_form("/messaging_help", HELP_TOKEN, "", "help-1");
        let no_proxy_auth = client.post(format!("{base}{SLASH}")).header("authorization",format!("Token {HELP_TOKEN}")).form(&help);
        assert_eq!(no_proxy_auth.send().await?.status(),StatusCode::UNAUTHORIZED);
        assert_eq!(slash(&client,&base,MODEL_TOKEN,&help).send().await?.status(),StatusCode::UNAUTHORIZED);
        let with = |key,value| {
            let mut modified = help.clone();
            modified.iter_mut().find(|(name,_)|*name == key).unwrap().1 = value;
            modified
        };
        for key in ["team_id", "channel_id", "user_id"] {
            assert_eq!(slash(&client,&base,HELP_TOKEN,&with(key,SIBLING)).send().await?.status(),StatusCode::FORBIDDEN);
        }
        let missing_root: Vec<_> = help.iter().copied().filter(|(key,_)|*key != "root_id").collect();
        assert_eq!(slash(&client,&base,HELP_TOKEN,&missing_root).send().await?.status(),StatusCode::BAD_REQUEST);
        assert_eq!(slash(&client,&base,HELP_TOKEN,&with("command","/reset")).send().await?.status(),StatusCode::FORBIDDEN);
        let mut duplicate = help.clone();
        duplicate.push(("user_id",USER));
        assert_eq!(slash(&client,&base,HELP_TOKEN,&duplicate).send().await?.status(),StatusCode::BAD_REQUEST);
        let too_big = "x".repeat(17_000);
        assert_eq!(slash(&client,&base,HELP_TOKEN,&with("text",too_big.as_str())).send().await?.status(),StatusCode::PAYLOAD_TOO_LARGE);
        let res = slash(&client,&base,HELP_TOKEN,&help).send().await.context("private native receiver did not accept slash POSTs")?;
        assert_eq!(res.status(),StatusCode::OK);
        let help_reply: Value = res.json().await?;
        assert_eq!(help_reply["response_type"],"ephemeral");
        assert!(help_reply["text"].as_str().unwrap().contains("/messaging_model"));
        assert_eq!(slash(&client,&base,HELP_TOKEN,&help).send().await?.status(),StatusCode::CONFLICT);
        let top_level: Value = slash(&client,&base,MODEL_TOKEN,&slash_form("/messaging_model",MODEL_TOKEN,"","main-model")).send().await?.json().await?;
        assert!(top_level["attachments"].is_null() && top_level["text"].as_str().unwrap().contains("inside an existing agent thread"));
        let model = slash_form("/messaging_model", MODEL_TOKEN, ROOT, "menu-1");
        let res = slash(&client,&base,MODEL_TOKEN,&model).send().await?;
        assert_eq!(res.status(),StatusCode::OK);
        let menu: Value = res.json().await?;
        assert_eq!(menu["response_type"],"ephemeral");
        let click = &menu["attachments"][0]["actions"][0];
        assert_eq!(click["type"],"select");
        assert_eq!(click["integration"]["url"],format!("https://private-fixture.example.test{ACTION}"));
        let options = click["options"].as_array().context("model command returned text, not a Mattermost dropdown")?;
        if native_closed {
            let current = options.iter().find(|row| row["text"] == "✓ fake").context("missing live native choice")?;
            let mut context = click["integration"]["context"].clone();
            context["selected_option"] = current["value"].clone();
            native_model::disconnect(root.path()).await?;
            let action = json!({"user_id":USER,"channel_id":CHANNEL,"team_id":TEAM,"post_id":POST,"type":"select","context":context});
            let reply: Value = client.post(format!("{base}{ACTION}")).header("x-messaging-mattermost-key",INGRESS).json(&action).send().await?.error_for_status()?.json().await?;
            assert_eq!(reply["ephemeral_text"],"That model menu is no longer current. Run /messaging_model again.");
            let reopened: Value = slash(&client,&base,MODEL_TOKEN,&slash_form("/messaging_model",MODEL_TOKEN,ROOT,"menu-after-exit")).send().await?.error_for_status()?.json().await?;
            assert_eq!(reopened["response_type"], "ephemeral");
            assert!(reopened["attachments"].is_null());
            assert!(reopened["text"].as_str().unwrap().starts_with("No model choices are available for this thread."));
            return native_model::assert_original_session_unchanged(root.path());
        }
        assert_eq!(options[0]["text"],"✓ Model One");
        assert_eq!(options[1]["text"],"Model Two");
        assert_ne!(options[1]["value"],"two");
        let mut context = click["integration"]["context"].clone();
        context["selected_option"] = options[1]["value"].clone();
        let action = json!({"user_id":USER,"channel_id":CHANNEL,"team_id":TEAM,"post_id":POST,"type":"select","context":context});
        let callback = |body: &Value| client.post(format!("{base}{ACTION}")).header("x-messaging-mattermost-key",INGRESS).json(body);
        assert_eq!(client.post(format!("{base}{ACTION}")).json(&action).send().await?.status(),StatusCode::UNAUTHORIZED);
        for (key,id) in [("user_id", OTHER),("channel_id",SIBLING),("team_id",SIBLING)] {
            let mut wrong = action.clone();
            wrong[key] = json!(id);
            assert_eq!(callback(&wrong).send().await?.status(),StatusCode::FORBIDDEN);
        }
        let mut wrong = action.clone();
        wrong["context"]["root"] = json!(SIBLING);
        assert_eq!(callback(&wrong).send().await?.status(),StatusCode::FORBIDDEN);
        wrong = action.clone();
        wrong["context"]["selected_option"] = json!("two");
        assert_eq!(callback(&wrong).send().await?.status(),StatusCode::BAD_REQUEST);
        let replacement: Value = slash(&client,&base,MODEL_TOKEN,&slash_form("/messaging_model",MODEL_TOKEN,ROOT,"replace-menu")).send().await?.json().await?;
        assert_eq!(callback(&action).send().await?.status(),StatusCode::GONE);
        let mut action = action;
        action["context"] = replacement["attachments"][0]["actions"][0]["integration"]["context"].clone();
        action["context"]["selected_option"] = replacement["attachments"][0]["actions"][0]["options"][1]["value"].clone();
        assert!(!requests(&audit).iter().any(|req| req["method"] == "session/set_config_option"));
        let res = callback(&action).send().await?;
        assert_eq!(res.status(),StatusCode::OK);
        let reply: Value = res.json().await?;
        assert!(reply["update"].is_null());
        assert_eq!(reply["ephemeral_text"],match outcome {
            SetOutcome::Applied => "Model selected for this Mattermost thread: Model Two.",
            _ => "Model change not confirmed. Run /messaging_model to check.",
        });
        assert_eq!(callback(&action).send().await?.status(),StatusCode::GONE);
        let updated: Value = slash(&client,&base,MODEL_TOKEN,&slash_form("/messaging_model",MODEL_TOKEN,ROOT,"menu-2")).send().await?.json().await?;
        let sibling: Value = slash(&client,&base,MODEL_TOKEN,&slash_form("/messaging_model",MODEL_TOKEN,SIBLING,"menu-3")).send().await?.json().await?;
        let expected_current = match outcome {
            SetOutcome::Applied => "Model Two",
            SetOutcome::Rejected => "Model One",
            SetOutcome::DifferentModel => "Model Three",
            SetOutcome::NativeClosed => unreachable!(),
        };
        assert_eq!(updated["text"], format!("Current model: {expected_current}"));
        assert!(sibling["text"].as_str().unwrap_or_default().contains("Model One"));
        let selected = &updated["attachments"][0]["actions"][0];
        let choice = selected["options"].as_array().unwrap().iter().find(|row| row["text"].as_str().unwrap().starts_with("✓ ")).unwrap();
        assert_eq!(choice["text"], format!("✓ {expected_current}"));
        action["context"] = selected["integration"]["context"].clone();
        action["context"]["selected_option"] = choice["value"].clone();
        let unchanged: Value = callback(&action).send().await?.error_for_status()?.json().await?;
        assert_eq!(unchanged["ephemeral_text"],"No model change requested. Run /messaging_model to view the choices.");
        let audit = requests(&audit);
        let setters: Vec<_> = audit.iter().filter(|r|r["method"] == "session/set_config_option").collect();
        assert_eq!(setters.len(),1);
        assert_eq!(setters[0]["params"],json!({"sessionId":"fixture","configId":config_id,"value":"two"}));
        assert!(!audit.iter().any(|r|r["method"] == "session/prompt"));
        Ok(())
    }.await;
    if let Some(status) = child.try_wait()? {
        ensure!(
            status.success(),
            "fixture service exited unexpectedly: {status}; {result:?}"
        );
    } else if result.is_ok() && cfg!(unix) {
        let status = Command::new("kill")
            .arg("-TERM")
            .arg(child.id().unwrap().to_string())
            .status()
            .await?;
        ensure!(
            status.success(),
            "could not signal the owned fixture gateway"
        );
        let status = tokio::time::timeout(Duration::from_secs(8), child.wait()).await??;
        if native_closed {
            // The dead HTTP server cannot acknowledge shutdown's interrupt.
            // The gateway reports that failure but still reaps its child.
            ensure!(status.code() == Some(1), "unexpected shutdown status: {status}");
            native_model::assert_reaped(root.path())?;
        } else {
            ensure!(status.success(), "fixture gateway shutdown: {status}");
        }
        assert!(
            tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_err()
        );
    } else {
        child.kill().await?;
    }
    platform.abort();
    result
}
