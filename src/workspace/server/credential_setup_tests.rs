use super::*;
use crate::gateway::Gateway;
use std::{process::Stdio, sync::atomic::AtomicUsize};

const USER: &str = "fixture-owner";
const PASSWORD: &str = "disposable credential owner password";
const BAD: &str = "synthetic-bad";
const GOOD: &str = "synthetic-good";
const API: &str = "/api/configuration";

fn cookie(response: &reqwest::Response) -> String {
    response.headers()[header::SET_COOKIE].to_str().unwrap()
        .split(';').next().unwrap().to_owned()
}

#[tokio::test]
async fn enrolled_connector_credentials_use_owner_revision_and_actual_identity() {
    let work=tempfile::tempdir().unwrap();
    let root=work.path().canonicalize().unwrap();
    fs::set_permissions(&root,fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["agents","agents/local","workspace"] {
        let path=root.join(name);
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path,fs::Permissions::from_mode(0o700)).unwrap();
    }
    let reserve=TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin=format!("http://{}",reserve.local_addr().unwrap());
    drop(reserve);
    let raw=json!({
        "stateDir":root.join("agents"),
        "agents":[{"id":"local","config":{"acp":{"command":"/bin/true","args":[]},"discord":{"enabled":false}}}],
        "privateWorkspace":{"directory":root.join("workspace"),"origin":origin,"owner":USER,"browserLogin":true,
            "agents":["local"],"connectorCredentialSetup":{"local":["discord","matrix"]}}
    });
    let manifest=root.join("gateway.json");
    fs::write(&manifest,raw.to_string()).unwrap();
    fs::set_permissions(&manifest,fs::Permissions::from_mode(0o600)).unwrap();
    let key=crate::workspace::issue_access_key(&root.join("workspace"),false).unwrap();
    let code=crate::workspace::issue_enrollment(&root.join("workspace")).unwrap();
    let mut gateway=Gateway::load(raw.clone(),&BTreeMap::new()).unwrap();
    let config=gateway.workspace.take().unwrap();
    let agent=gateway.agents.pop().unwrap();
    let mut bridge=Bridge::new_for_gateway(agent.config,BTreeMap::new(),agent.state.join("sessions"),agent.home_link).unwrap();
    bridge.bind_workspace_state(&agent.state).unwrap();
    let editor=super::super::ConfigurationEditor::open(&manifest,&config,BTreeMap::new(),&raw).unwrap();
    let mut workspace=Workspace::bind(config,BTreeMap::from([("local".into(),Arc::new(bridge))])).unwrap()
        .with_configuration_editor(editor);
    let provider=TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider_origin=format!("http://{}",provider.local_addr().unwrap());
    let calls=Arc::new(AtomicUsize::new(0));
    let router=Router::new().route("/api/v10/users/@me",get(|State(calls):State<Arc<AtomicUsize>>, headers:HeaderMap|async move{
        calls.fetch_add(1,Ordering::SeqCst);
        if headers["authorization"] == "Bot synthetic-good" {
            Json(json!({"id":"fixture-bot","bot":true})).into_response()
        } else {
            (StatusCode::UNAUTHORIZED,"private provider response").into_response()
        }
    })).with_state(calls.clone());
    let provider_task=tokio::spawn(async move { axum::serve(provider,router).await.unwrap(); });
    Arc::get_mut(&mut workspace.core).unwrap().credential_fixture_origin=Some(provider_origin);
    let (stop,stopped)=watch::channel(false);
    let service=tokio::spawn(workspace.serve(stopped));
    let client=reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy()
        .timeout(Duration::from_secs(8)).build().unwrap();
    if std::env::var_os("SOULSTEADS_CREDENTIAL_BROWSER").is_some() {
        // Synthetic proof only, passed on private stdin; never put it in argv.
        use tokio::io::AsyncWriteExt;
        let mut child=tokio::process::Command::new("node")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"),"/tests/fixtures/browser-credential-setup.mjs"))
            .stdin(Stdio::piped()).spawn().unwrap();
        let mut stdin=child.stdin.take().unwrap();
        stdin.write_all(json!({"origin":origin,"key":key,"code":code,"username":USER,"password":PASSWORD}).to_string().as_bytes()).await.unwrap();
        drop(stdin);
        assert!(child.wait().await.unwrap().success());
        assert_eq!(calls.load(Ordering::SeqCst),3);
    } else {
        let legacy=client.post(format!("{origin}/login")).header("Origin",&origin).form(&[("access_key",&key)])
            .send().await.unwrap();
        assert_eq!(legacy.status(),StatusCode::SEE_OTHER);
        let legacy_cookie=cookie(&legacy);
        let cfg=client.get(format!("{origin}{API}")).header("Cookie",&legacy_cookie).send().await.unwrap().json::<Value>().await.unwrap();
        assert_eq!(cfg["credentialOwnerSession"],false);
        let stage=|cookie:&str, revision:&Value, token:&str| {
            client.post(format!("{origin}{API}/stage-credentials")).header("Origin",&origin).header("Cookie",cookie)
                .json(&json!({"agent":"local","connector":"discord","revision":revision,"values":{"botToken":token}}))
        };
        assert_eq!(stage(&legacy_cookie,&cfg["revision"],GOOD).send().await.unwrap().status(),StatusCode::FORBIDDEN);
        let enrolled=client.post(format!("{origin}/owner/enroll")).header("Origin",&origin)
            .form(&[("code",code.as_str()),("username",USER),("password",PASSWORD)]).send().await.unwrap();
        assert_eq!(enrolled.status(),StatusCode::SEE_OTHER);
        let signed=client.post(format!("{origin}/owner/login")).header("Origin",&origin)
            .form(&[("username",USER),("password",PASSWORD)]).send().await.unwrap();
        assert_eq!(signed.status(),StatusCode::SEE_OTHER);
        let owner_cookie=cookie(&signed);
        let get=|| client.get(format!("{origin}{API}")).header("Cookie",&owner_cookie);
        let cfg=get().send().await.unwrap().json::<Value>().await.unwrap();
        assert_eq!(cfg["credentialOwnerSession"],true);
        let revision=cfg["revision"].clone();
        let forbidden=client.post(format!("{origin}{API}/stage-credentials")).header("Origin",&origin).header("Cookie",&owner_cookie)
            .json(&json!({"agent":"local","connector":"matrix","revision":revision,"values":{"accessToken":"never-send-to-default"}}))
            .send().await.unwrap();
        assert_eq!(forbidden.status(),StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(calls.load(Ordering::SeqCst),0);
        let bad=stage(&owner_cookie,&revision,BAD).send().await.unwrap();
        assert_eq!(bad.status(),StatusCode::OK);
        let text=bad.text().await.unwrap();
        assert!(!text.contains(BAD));
        let cfg:Value=serde_json::from_str(&text).unwrap();
        let test=|revision:&Value| client.post(format!("{origin}{API}/test-credentials")).header("Origin",&origin).header("Cookie",&owner_cookie)
            .json(&json!({"agent":"local","connector":"discord","revision":revision}));
        assert_eq!(test(&cfg["revision"]).send().await.unwrap().json::<Value>().await.unwrap()["status"],"invalid_or_unreachable");
        let good=stage(&owner_cookie,&cfg["revision"],GOOD).send().await.unwrap();
        assert_eq!(good.status(),StatusCode::OK);
        let cfg=good.json::<Value>().await.unwrap();
        let verified=test(&cfg["revision"]).send().await.unwrap().json::<Value>().await.unwrap();
        assert_eq!(verified["status"],"authenticated");
        assert_eq!(verified["consumerStarted"],false);
        let patch=|revision:&Value, values:Value| client.patch(format!("{origin}{API}")).header("Origin",&origin).header("Cookie",&owner_cookie)
            .json(&json!({"kind":"connector","agent":"local","connector":"discord","revision":revision,"values":values}));
        let changed=patch(&cfg["revision"],json!({"allowedUsers":["1"]})).send().await.unwrap();
        assert_eq!(changed.status(),StatusCode::OK);
        let new_cfg=changed.json::<Value>().await.unwrap();
        assert_eq!(test(&cfg["revision"]).send().await.unwrap().status(),StatusCode::CONFLICT);
        assert_eq!(calls.load(Ordering::SeqCst),2);
        assert_eq!(patch(&new_cfg["revision"],json!({"enabled":true})).send().await.unwrap().status(),StatusCode::UNPROCESSABLE_ENTITY);
        let verified=test(&new_cfg["revision"]).send().await.unwrap().json::<Value>().await.unwrap();
        assert_eq!(verified["status"],"authenticated");
        assert_eq!(patch(&new_cfg["revision"],json!({"enabled":true})).send().await.unwrap().status(),StatusCode::OK);
        assert_eq!(calls.load(Ordering::SeqCst),3);
    }
    let saved=fs::read_to_string(&manifest).unwrap();
    assert!(saved.contains(GOOD)&&!saved.contains(BAD));
    assert_eq!(fs::metadata(&manifest).unwrap().mode()&0o777,0o600);
    assert_eq!(serde_json::from_str::<Value>(&saved).unwrap()["agents"][0]["config"]["discord"]["enabled"],true);
    stop.send(true).unwrap();
    service.await.unwrap().unwrap();
    provider_task.abort();
}
