use soulsteads_messaging::acp::Options;
use soulsteads_messaging::native_server;
use std::{collections::BTreeMap, time::Duration};
fn options(script: &str) -> Options {
    Options {
        command: "python3".into(),
        args: vec!["-u".into(), "-c".into(), script.into()],
        cwd: std::env::temp_dir(),
        env: BTreeMap::new(),
        inherit_env: false,
        timeout: Duration::from_millis(500),
    }
}
#[tokio::test]
async fn native_server_refuses_legacy_acp_argument_before_launch() {
    let mut options = options(
        "import sys,json; print(json.dumps({'url':'http://127.0.0.1:4096'}),flush=True); sys.stdin.read()",
    );
    options.args.push("acp".into());
    if let Ok(server) = native_server::NativeServer::start(options).await {
        server.shutdown().await.unwrap();
        panic!("Legacy ACP argument must not reach native serve");
    }
}
#[cfg(unix)]
#[tokio::test]
async fn native_server_owns_a_distinct_process_group() {
    let server = native_server::NativeServer::start(options("import os,sys,json; assert os.getpgrp()==os.getpid(); print(json.dumps({'url':'http://127.0.0.1:4096'}),flush=True); sys.stdin.read()" )).await.unwrap();
    server.shutdown().await.unwrap();
}
#[tokio::test]
async fn lease_closure_exits_owned_child() {
    let server = native_server::NativeServer::start(options("import os,sys,json; assert len(os.environ['OPENCODE_PASSWORD']) >= 32; assert '--stdio' in sys.argv; print(json.dumps({'url':'http://127.0.0.1:4096'}),flush=True); sys.stdin.read()" )).await.unwrap();
    let _client = server.client();
    server.shutdown().await.unwrap();
}
#[tokio::test]
async fn public_readiness_endpoint_is_rejected() {
    assert!(
        native_server::NativeServer::start(options(
            "import json; print(json.dumps({'url':'http://192.0.2.1:4096'}),flush=True); input()"
        ))
        .await
        .is_err()
    );
}
#[tokio::test]
async fn oversized_readiness_is_rejected() {
    assert!(
        native_server::NativeServer::start(options("print('x'*20000,flush=True); input()"))
            .await
            .is_err()
    );
}
#[tokio::test]
async fn readiness_timeout_is_bounded() {
    assert!(
        native_server::NativeServer::start(options("import time; time.sleep(10)"))
            .await
            .is_err()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn dropping_pending_native_startup_retires_owned_descendant_listener() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut options = options(
        r#"import subprocess,sys,time
subprocess.Popen([sys.executable, '-u', '-c', '''import pathlib,socket,time
sock = socket.socket()
sock.bind(('127.0.0.1',0))
sock.listen()
pathlib.Path('port').write_text(str(sock.getsockname()[1]))
while not pathlib.Path('release').exists(): time.sleep(.01)
'''])
while True: time.sleep(.05)
"#,
    );
    options.cwd = root.path().to_path_buf();
    // The synthetic Python parent resolves its own interpreter for its child.
    options.env.insert("PATH".into(), std::env::var("PATH")?);
    options.timeout = Duration::from_secs(15);
    let mut startup = Box::pin(native_server::NativeServer::start(options));
    let port = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            result = &mut startup => match result { Ok(_) => panic!("native startup completed before readiness"), Err(error) => panic!("native fixture failed before readiness: {error:#}") },
            port = async {
                loop {
                    if let Ok(text) = std::fs::read_to_string(root.path().join("port"))
                        && let Ok(port) = text.parse::<u16>() { break port; }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            } => port,
        }
    }).await?;
    let address = (std::net::Ipv4Addr::LOCALHOST, port);
    // Positive control: the descendant really owns a live local listener.
    drop(tokio::net::TcpStream::connect(address).await?);
    drop(startup);
    let result = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if tokio::net::TcpStream::connect(address)
                .await
                .is_err_and(|err| err.kind() == std::io::ErrorKind::ConnectionRefused)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    // Always release the synthetic descendant if the pre-fix control failed.
    std::fs::write(root.path().join("release"), "")?;
    assert!(
        result.is_ok(),
        "dropping native readiness left an owned descendant listener running"
    );
    Ok(())
}
