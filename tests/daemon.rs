//! 結合テスト: `field` コマンドを常駐させたときの振る舞い（launchd などで動かす形）。
//!
//! - 標準入力がすぐ閉じても（`< /dev/null`）終わらず、QUIC で `~hq`（引数なしの既定）に入れる
//! - SIGTERM で field を止めてから、正常に（exit 0）終わる（`field relay` も同じ）
//! - `--field` を省いた `set` / `watch` / `relay` / `ps` は、つなぐ先に一覧（`List`）を聞いて決める
#![cfg(unix)]

use std::net::SocketAddr;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStdout, Command};

use field::client::FieldSlave;
use field::core::FieldKey;

mod common;
use common::Issuer;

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

const TOKEN_ENV: &str = "CLUB_FIELD_JOIN_TOKEN";

/// 一時ファイルの JWKS。Drop で消す
struct JwksFile(std::path::PathBuf);

impl JwksFile {
    fn write(name: &str, issuer: &Issuer) -> Self {
        let file = format!("field-daemon-{name}-{}.json", std::process::id());
        let path = std::env::temp_dir().join(file);
        std::fs::write(&path, issuer.jwks()).unwrap();
        Self(path)
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for JwksFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn studio() -> FieldKey {
    FieldKey::parse("~studio").unwrap()
}

fn hq() -> FieldKey {
    FieldKey::parse("~hq").unwrap()
}

/// `field` を一度動かして、終わるまで待つ（`set` / `ps` / 断られる `watch`）
async fn run(args: &[&str]) -> std::process::Output {
    within(
        &format!("field {args:?}"),
        Command::new(env!("CARGO_BIN_EXE_field"))
            .args(args)
            .env_remove(TOKEN_ENV)
            .stdin(Stdio::null())
            .output(),
    )
    .await
    .expect("field を動かせない")
}

fn text(output: &std::process::Output) -> String {
    format!(
        "status {:?}\n--- stdout\n{}--- stderr\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[tokio::test]
async fn up_survives_stdin_eof_and_stops_on_sigterm() {
    // 引数なし（既定の `~hq`）で、待ち受けだけ空いているポートにする
    let mut up = Daemon::spawn(&["up", "--listen", "[::1]:0", "--set", "light=0.8"]).await;

    // 標準入力はすぐ閉じているが、終わらない
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(up.is_running(), "標準入力が閉じて終わってしまった");

    // QUIC で `~hq` に入れて、頼みも通る
    let slave = within("入る", FieldSlave::join(up.addr, &hq()))
        .await
        .expect("~hq に入れない");
    assert_eq!(
        (slave.info().owner.as_str(), slave.info().name.as_str()),
        ("", "hq")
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
        "~studio",
        "--field",
        "@mako~live",
        "--set",
        "@mako~live camera=wide",
    ])
    .await;
    let studio = within("~studio に入る", FieldSlave::join(up.addr, &studio()))
        .await
        .unwrap();
    let live_key = FieldKey::parse("@mako~live").unwrap();
    let live = within("@mako~live に入る", FieldSlave::join(up.addr, &live_key))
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
    // `--field` を省くと、上流に一覧を聞いて、ただ 1 つの `~hq` を中継する
    let mut relay = Daemon::spawn(&["relay", "--connect", &connect, "--listen", "[::1]:0"]).await;
    let leaf = within("中継に入る", FieldSlave::join(relay.addr, &hq()))
        .await
        .expect("中継の ~hq に入れない");
    assert_eq!(leaf.get("light").map(|s| s.value()), Some(json!(1)));
    assert!(relay.is_running());

    let (status, rest) = relay.terminate().await;
    assert!(status.success(), "中継が exit 0 で終わらない: {status:?}");
    assert!(rest.iter().any(|line| line == "止める"), "{rest:?}");
    let (status, _) = up.terminate().await;
    assert!(status.success(), "exit 0 で終わらない: {status:?}");
}

#[tokio::test]
async fn set_watch_ps_find_the_only_field() {
    let up = Daemon::spawn(&["up", "--listen", "[::1]:0", "--set", "light=0.8"]).await;
    let connect = up.addr.to_string();

    // set: `--field` なしで `~hq` に入り、頼みが確定する
    let out = run(&["set", "--connect", &connect, "light", "0.5"]).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("light = 0.5（rev 2）"),
        "{}",
        text(&out)
    );

    // ps: 一覧の field を表示する
    let out = run(&["ps", "--connect", &connect]).await;
    assert!(out.status.success(), "{}", text(&out));
    let ps = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(ps.contains("field: running — ~hq（"), "{}", text(&out));
    assert!(ps.contains("要素 1 個"), "{}", text(&out));

    // watch: `--field` なしで `~hq` に入る
    let mut watch = Command::new(env!("CARGO_BIN_EXE_field"))
        .args(["watch", "--connect", &connect])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("field watch を動かせない");
    let mut lines = BufReader::new(watch.stdout.take().unwrap()).lines();
    let first = within("watch の最初の行", lines.next_line())
        .await
        .unwrap()
        .expect("watch が何も出さずに終わった");
    assert!(first.starts_with("入った: ~hq（"), "{first}");
    let _ = watch.kill().await;

    let (status, _) = up.terminate().await;
    assert!(status.success(), "exit 0 で終わらない: {status:?}");
}

#[tokio::test]
async fn many_fields_need_a_target() {
    let up = Daemon::spawn(&[
        "up",
        "--listen",
        "[::1]:0",
        "--field",
        "@mako~live",
        "--field",
        "~hq",
    ])
    .await;
    let connect = up.addr.to_string();
    let expected = format!(
        "{connect} には複数の field が動いている（~hq, @mako~live）。--field <TARGET> で選んでください"
    );

    // set / watch / relay は、一覧を添えて断る（入らない・待ち受けない）
    for args in [
        vec!["set", "--connect", connect.as_str(), "light", "1"],
        vec!["watch", "--connect", connect.as_str()],
        vec![
            "relay",
            "--connect",
            connect.as_str(),
            "--listen",
            "[::1]:0",
        ],
    ] {
        let out = run(&args).await;
        assert!(!out.status.success(), "{args:?}: {}", text(&out));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(&expected),
            "{args:?}: {}",
            text(&out)
        );
    }

    // `--field` で選べば入れる
    let out = run(&[
        "set",
        "--connect",
        &connect,
        "--field",
        "@mako~live",
        "camera",
        "wide",
    ])
    .await;
    assert!(out.status.success(), "{}", text(&out));

    // ps は全部を表示する（持ち主 → 名前の順）
    let out = run(&["ps", "--connect", &connect]).await;
    assert!(out.status.success(), "{}", text(&out));
    let ps = String::from_utf8_lossy(&out.stdout).into_owned();
    let hq_at = ps
        .find("field: running — ~hq（")
        .unwrap_or_else(|| panic!("{}", text(&out)));
    let live_at = ps
        .find("field: running — @mako~live（")
        .unwrap_or_else(|| panic!("{}", text(&out)));
    assert!(hq_at < live_at, "{}", text(&out));

    // `--field` で指せば、その 1 つだけ
    let out = run(&["ps", "--connect", &connect, "--field", "@mako~live"]).await;
    assert!(out.status.success(), "{}", text(&out));
    let ps = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        ps.contains("field: running — @mako~live（"),
        "{}",
        text(&out)
    );
    assert!(!ps.contains("~hq"), "{}", text(&out));

    let (status, _) = up.terminate().await;
    assert!(status.success(), "exit 0 で終わらない: {status:?}");
}

#[tokio::test]
async fn nothing_listening_is_stopped_for_ps_and_an_error_for_set() {
    // 空いているポート（誰も待ち受けていない）
    let port = std::net::UdpSocket::bind("[::1]:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let connect = format!("[::1]:{port}");
    let out = run(&["ps", "--connect", &connect]).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("field: stopped"),
        "{}",
        text(&out)
    );
    let out = run(&["set", "--connect", &connect, "light", "1"]).await;
    assert!(!out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("に動いている field を聞けない"),
        "{}",
        text(&out)
    );
}

#[tokio::test]
async fn outside_addresses_need_a_readable_jwks() {
    for args in [
        vec!["up", "--listen", "0.0.0.0:0"],
        vec!["up", "-d", "--listen", "[::]:17879"],
        vec!["relay", "--listen", "0.0.0.0:0"],
    ] {
        let out = run(&args).await;
        assert!(!out.status.success(), "{args:?}: {}", text(&out));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("--jwks <PATH> で認可を有効にする"),
            "{args:?}: {}",
            text(&out)
        );
    }
    let out = run(&["up", "--listen", "0.0.0.0:0", "--jwks", "/nonexistent.json"]).await;
    assert!(!out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("JWKS を読めない: /nonexistent.json"),
        "{}",
        text(&out)
    );
}

#[tokio::test]
async fn guarded_up_and_relay_take_tokens() {
    let issuer = Issuer::new("k1");
    let jwks = JwksFile::write("guarded", &issuer);
    let performer = issuer.admit("~hq", "performer", "usr_mako");
    let audience = issuer.admit("~hq", "audience", "usr_alice");
    // `--jwks` があれば、外から届くアドレスで待ち受けられる
    let up = Daemon::spawn(&["up", "--listen", "0.0.0.0:0", "--jwks", jwks.path()]).await;
    assert!(up.addr.ip().is_unspecified());
    let connect = format!("127.0.0.1:{}", up.addr.port());

    // ps: トークンが無くても stopped とは言わない
    let out = run(&["ps", "--connect", &connect]).await;
    assert!(out.status.success(), "{}", text(&out));
    let expected =
        format!("field: running（認可あり — 状態を見るには --token が要る） — ~hq（{connect}）");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains(&expected),
        "{}",
        text(&out)
    );
    // 置いていない field は、認可で断られても running とは言わない
    let out = run(&["ps", "--connect", &connect, "--field", "~typo"]).await;
    let ps = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(ps.contains("field: stopped"), "{}", text(&out));
    assert!(!ps.contains("field: running"), "{}", text(&out));
    let out = run(&["ps", "--connect", &connect, "--token", &audience]).await;
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("field: running — ~hq（"),
        "{}",
        text(&out)
    );

    // loopback でない先は、確かめられないので stopped とは言わない（192.0.2.1 は文書用のアドレス）
    let out = run(&["ps", "--connect", "192.0.2.1:7879"]).await;
    assert!(out.status.success(), "{}", text(&out));
    let ps = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(ps.contains("field: 分からない"), "{}", text(&out));
    assert!(!ps.contains("stopped"), "{}", text(&out));

    // set: 無ければ断られ、環境変数でも引数でも渡せる
    let out = run(&["set", "--connect", &connect, "light", "1"]).await;
    assert!(!out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unauthorized"),
        "{}",
        text(&out)
    );
    let out = Command::new(env!("CARGO_BIN_EXE_field"))
        .args(["set", "--connect", &connect, "light", "1"])
        .env(TOKEN_ENV, &performer)
        .output()
        .await
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));

    // relay: 上流には --token、下流には --jwks
    let relay = Daemon::spawn(&[
        "relay",
        "--connect",
        &connect,
        "--token",
        &performer,
        "--listen",
        "[::1]:0",
        "--jwks",
        jwks.path(),
    ])
    .await;
    let through = relay.addr.to_string();
    let set = async |slot: &str| {
        run(&[
            "set",
            "--connect",
            &through,
            "--token",
            &audience,
            slot,
            "1",
        ])
        .await
    };
    let out = set("presence.usr_alice.avatar").await;
    assert!(out.status.success(), "{}", text(&out));
    let out = set("light").await;
    assert!(!out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("forbidden"),
        "{}",
        text(&out)
    );

    for daemon in [relay, up] {
        let (status, _) = daemon.terminate().await;
        assert!(status.success(), "exit 0 で終わらない: {status:?}");
    }
}

/// 入れない相手が大きな名札で断られ続けても、ログ（stderr）は太らない
#[tokio::test]
async fn refused_strangers_cannot_fill_the_log() {
    let issuer = Issuer::new("k1");
    let jwks = JwksFile::write("flood", &issuer);
    let mut up = Command::new(env!("CARGO_BIN_EXE_field"))
        .args(["up", "--listen", "[::1]:0", "--jwks", jwks.path()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(up.stdout.take().unwrap()).lines();
    let first = within("最初の行", stdout.next_line())
        .await
        .unwrap()
        .unwrap();
    let (_, rest) = first.split_once("待ち受け ").unwrap();
    let addr: SocketAddr = rest.trim_end_matches('）').parse().unwrap();

    let huge = FieldKey::new("x".repeat(1_000_000), "hq");
    for key in [&huge, &huge, &hq(), &hq(), &hq()] {
        let refused = within("断られる", FieldSlave::join(addr, key)).await;
        assert!(refused.is_err_and(|error| error.to_string().contains("unauthorized")));
    }
    up.kill().await.unwrap();
    let mut log = String::new();
    let mut stderr = up.stderr.take().unwrap();
    tokio::io::AsyncReadExt::read_to_string(&mut stderr, &mut log)
        .await
        .unwrap();
    assert!(log.contains("入場を断った（置いていない field）"), "{log}");
    assert!(log.len() < 2_000, "{} バイト", log.len());
}
