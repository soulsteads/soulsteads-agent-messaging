use super::*;
use crate::{
    backend::PromptControl,
    goal_status::{
        self,
        tests::{denied, verified, waiting},
    },
};

const PEER: &str = r#"
import json, sys
mode, status_raw, terminal_raw = sys.argv[1:]
live, terminal = json.loads(status_raw), json.loads(terminal_raw)
key = "soulsteads/goal-status"
session = live["sessionId"]

def send(**message):
    print(json.dumps(dict(jsonrpc="2.0", **message)), flush=True)

for line in sys.stdin:
    request = json.loads(line)
    method, params = request["method"], request["params"]
    if method == "initialize":
        offered = params["clientCapabilities"].get("_meta", {}).get(key)
        if offered != (None if mode == "generic" else {"version":1}):
            sys.exit(2)
        meta = {key: {"version":1, "unknown":True}} if mode == "bad-echo" else {key:{"version":1}}
        send(id=request["id"], result={"protocolVersion":1, "agentCapabilities":{"_meta":meta}})
    elif method == "session/new":
        send(method="_soulsteads/goal-status", params=live)
        send(id=request["id"], result={"sessionId":session})
    elif method == "session/prompt":
        if params["sessionId"] != session:
            sys.exit(3)
        send(method="session/update", params={"sessionId":session,"update":{
            "sessionUpdate":"agent_message_chunk", "content":{"type":"text","text":"Goal verified!"
        }}})
        if mode == "events":
            send(method="_soulsteads/goal-status", params=live)
            foreign = dict(terminal, runId="fcf81571-0051-4983-a8b5-a0686cc4bd78")
            send(method="_soulsteads/goal-status", params=foreign)
        if mode == "only-error":
            send(id=request["id"], error={"code":-32603,"message":"Permission denied","data":{key:terminal}})
        else:
            send(id=request["id"], result={"stopReason":"end_turn","_meta":{key:terminal}})
    else:
        sys.exit(4)
"#;

#[tokio::test]
async fn goal_status_negotiation_and_terminal_metadata_are_scoped_to_the_prompt() {
    for mode in ["generic", "bad-echo", "events", "only-result", "only-error"] {
        let dir = tempfile::tempdir().unwrap();
        let live = waiting();
        let terminal = if mode == "only-error" {
            denied()
        } else {
            verified()
        };
        let client = Client::connect_scoped(
            Options {
                command: "python3".into(),
                args: vec![
                    "-c".into(),
                    PEER.into(),
                    mode.into(),
                    live.to_string(),
                    terminal.to_string(),
                ],
                cwd: dir.path().into(),
                env: BTreeMap::new(),
                inherit_env: false,
                timeout: Duration::from_secs(5),
            },
            vec![],
            mode != "generic",
        )
        .await
        .unwrap();
        let session = client.new_session().await.unwrap();
        let (_cancel, rx) = watch::channel(false);
        let (mut control, _) = PromptControl::new(rx, Arc::new(|_, _| {}));
        let status = goal_status::Status::default();
        control.goal = Some(goal_status::Active {
            session,
            status: status.clone(),
        });
        assert!(status.latest().is_none());
        let response = tokio::time::timeout(
            Duration::from_secs(5),
            client.prompt_controlled("Run goal", vec![], Some(&control)),
        )
        .await
        .unwrap();
        let projection = status.latest().map(|snapshot| snapshot.browser_view(None));
        if matches!(mode, "generic" | "bad-echo") {
            assert!(projection.is_none(), "{mode}");
        } else {
            let projection = projection.unwrap();
            assert_eq!(projection["terminal"], true, "{mode}");
            assert_eq!(projection["disposition"], terminal["disposition"], "{mode}");
            assert_eq!(projection["reason"], terminal["reason"], "{mode}");
        }
        if mode == "only-error" {
            assert!(
                response
                    .unwrap_err()
                    .to_string()
                    .contains("Permission denied")
            );
        } else {
            assert_eq!(response.unwrap().text, "Goal verified!");
        }
        client.shutdown().await.unwrap();
    }
}
