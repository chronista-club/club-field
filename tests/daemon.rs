//! 結合テスト: `field` コマンドを常駐させたときの振る舞い（launchd などで動かす形）。
//!
//! - 標準入力がすぐ閉じても（`< /dev/null`）終わらず、QUIC で `#studio` に入れる
//! - SIGTERM で field を止めてから、正常に（exit 0）終わる（`field relay` も同じ）
#![cfg(unix)]

use std::net::SocketAddr;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStdout, Command};

use field::client::FieldSlave;
use field::core::FieldKey;

const PATIENCE: Duration = Duration::from_secs(10);

async fn within<T>(what: &str, work: impl Future<Output = T>) -> T {
    tokio::time::timeout(PATIENCE, work)
        .await
        .unwrap_or_else(|_| panic!("時間切れ: {what}"))
}

/// 常駐させた `field`。標準入力は `/dev/null`（すぐ閉じる）
struct Daemon {
    child: Child,
    stdout: Lines<BufReader<ChildStdout>>,
    addr: SocketAddr,
}

impl Daemon {
    /// 動かして、最初の行（`…待ち受け <addr>）`）から待ち受け先を読む
    async fn spawn(args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_field"))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("field を動かせない");
        let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        let first = within("最初の行", stdout.next_line())
            .await
            .unwrap()
            .expect("何も出さずに終わった");
        let addr = first
            .split_once("待ち受け ")
            .and_then(|(_, rest)| rest.split_once('）'))
            .map(|(addr, _)| addr.parse().expect("待ち受け先が読めない"))
            .unwrap_or_else(|| panic!("待ち受け先が出ていない: {first}"));
        Self {
            child,
            stdout,
            addr,
        }
    }

    fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// SIGTERM を送り、終わるのを待つ。残りの出力も返す
    async fn terminate(mut self) -> (ExitStatus, Vec<String>) {
        let pid = self.child.id().expect("もう終わっている").to_string();
        let sent = std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap();
        assert!(sent.success(), "SIGTERM を送れない");
        let status = within("SIGTERM で終わる", self.child.wait()).await.unwrap();
        let mut rest = Vec::new();
        while let Ok(Some(line)) = self.stdout.next_line().await {
            rest.push(line);
        }
        (status, rest)
    }
}

fn studio() -> FieldKey {
    FieldKey::parse("#studio").unwrap()
}

#[tokio::test]
async fn up_survives_stdin_eof_and_stops_on_sigterm() {
    // 引数なし（既定の `#studio`）で、待ち受けだけ空いているポートにする
    let mut up = Daemon::spawn(&["up", "--listen", "[::1]:0", "--set", "light=0.8"]).await;

    // 標準入力はすぐ閉じているが、終わらない
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(up.is_running(), "標準入力が閉じて終わってしまった");

    // QUIC で `#studio` に入れて、頼みも通る
    let slave = within("入る", FieldSlave::join(up.addr, &studio()))
        .await
        .expect("#studio に入れない");
    assert_eq!(
        (slave.info().owner.as_str(), slave.info().name.as_str()),
        ("", "studio")
    );
    assert_eq!(slave.get("light").map(|s| s.value()), Some(json!(0.8)));
    let confirmed = within("頼む", slave.set("camera", json!("wide")))
        .await
        .unwrap();
    assert_eq!(confirmed.value(), json!("wide"));
    assert!(up.is_running());

    // SIGTERM で field を止めてから、正常に終わる
    let (status, rest) = up.terminate().await;
    assert!(status.success(), "exit 0 で終わらない: {status:?}");
    assert!(rest.iter().any(|line| line == "止める"), "{rest:?}");
}

#[tokio::test]
async fn up_runs_many_fields_in_one_process() {
    let up = Daemon::spawn(&[
        "up",
        "--listen",
        "[::1]:0",
        "--field",
        "#studio",
        "--field",
        "@mako#live",
        "--set",
        "@mako#live camera=wide",
    ])
    .await;
    let studio = within("#studio に入る", FieldSlave::join(up.addr, &studio()))
        .await
        .unwrap();
    let live_key = FieldKey::parse("@mako#live").unwrap();
    let live = within("@mako#live に入る", FieldSlave::join(up.addr, &live_key))
        .await
        .unwrap();
    assert_eq!(studio.get("camera"), None);
    assert_eq!(live.get("camera").map(|s| s.value()), Some(json!("wide")));
    let (status, _) = up.terminate().await;
    assert!(status.success(), "exit 0 で終わらない: {status:?}");
}

#[tokio::test]
async fn relay_stops_on_sigterm() {
    let up = Daemon::spawn(&["up", "--listen", "[::1]:0", "--set", "light=1"]).await;
    let connect = up.addr.to_string();
    let mut relay = Daemon::spawn(&[
        "relay",
        "--field",
        "#studio",
        "--connect",
        &connect,
        "--listen",
        "[::1]:0",
    ])
    .await;
    let leaf = within("中継に入る", FieldSlave::join(relay.addr, &studio()))
        .await
        .expect("中継の #studio に入れない");
    assert_eq!(leaf.get("light").map(|s| s.value()), Some(json!(1)));
    assert!(relay.is_running());

    let (status, rest) = relay.terminate().await;
    assert!(status.success(), "中継が exit 0 で終わらない: {status:?}");
    assert!(rest.iter().any(|line| line == "止める"), "{rest:?}");
    let (status, _) = up.terminate().await;
    assert!(status.success(), "exit 0 で終わらない: {status:?}");
}
