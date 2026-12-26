//! 結合テスト: 常駐のライフサイクル（`field up -d` / `ps` / `down` / `remove`）。
//!
//! macOS では本物の launchd に、試験用の一意なラベル（`club.chronista.field.test.<pid>`）・
//! 一時ディレクトリの置き場（`CLUB_FIELD_SERVICE_HOME`）・空いているポートで載せる。
//! 途中で panic しても、Drop で launchd から降ろして置き場を消す。
//! ほかの OS では `up -d` / `down` / `remove` が断り、`ps` が exit 0 で終わることを確かめる。
#![cfg(unix)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Output;

use tokio::process::Command;

use field::service::{HOME_ENV, LABEL_ENV};

#[cfg(target_os = "macos")]
mod common;

/// 試験用の置き場とラベル。Drop で launchd から降ろし、置き場を消す
struct Sandbox {
    label: String,
    home: PathBuf,
    addr: SocketAddr,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let pid = std::process::id();
        let home = std::env::temp_dir().join(format!("club-field-{name}-{pid}-{nanos}"));
        std::fs::create_dir_all(&home).unwrap();
        // 空いているポート（QUIC なので UDP で探す）
        let port = std::net::UdpSocket::bind("[::1]:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Self {
            label: format!("club.chronista.field.test.{name}.{pid}"),
            home: home.canonicalize().unwrap(),
            addr: SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], port)),
        }
    }

    async fn field(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_field"))
            .args(args)
            .env(LABEL_ENV, &self.label)
            .env(HOME_ENV, &self.home)
            .env_remove("CLUB_FIELD_JOIN_TOKEN")
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .expect("field を動かせない")
    }

    #[cfg(target_os = "macos")]
    fn short_name(&self) -> String {
        self.label.replacen("club.chronista.field", "club-field", 1)
    }

    #[cfg(target_os = "macos")]
    fn bin(&self) -> PathBuf {
        self.home
            .join(".local/share")
            .join(self.short_name())
            .join("bin/field")
    }

    #[cfg(target_os = "macos")]
    fn data_dir(&self) -> PathBuf {
        self.home.join(".local/share").join(self.short_name())
    }

    #[cfg(target_os = "macos")]
    fn plist(&self) -> PathBuf {
        self.home
            .join("Library/LaunchAgents")
            .join(format!("{}.plist", self.label))
    }

    #[cfg(target_os = "macos")]
    fn log(&self) -> PathBuf {
        self.home
            .join("Library/Logs")
            .join(format!("{}.log", self.short_name()))
    }

    #[cfg(target_os = "macos")]
    fn target(&self) -> String {
        format!("gui/{}/{}", uid(), self.label)
    }

    #[cfg(target_os = "macos")]
    fn is_loaded(&self) -> bool {
        std::process::Command::new("launchctl")
            .args(["print", &self.target()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("launchctl")
            .args(["bootout", &self.target()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

#[cfg(target_os = "macos")]
fn uid() -> String {
    let out = std::process::Command::new("id").arg("-u").output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn text(output: &Output) -> String {
    format!(
        "status {:?}\n--- stdout\n{}--- stderr\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[tokio::test]
async fn test_label_refuses_production_port_and_real_home() {
    let sandbox = Sandbox::new("guard");
    let out = sandbox.field(&["up", "-d", "--listen", "[::1]:7879"]).await;
    assert!(!out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("ポート 7879 は本番の待ち受け"),
        "{}",
        text(&out)
    );

    // 置き場を差し替えずに試験用ラベルを使うと断る
    let real_home = std::env::var("HOME").unwrap();
    let listen = sandbox.addr.to_string();
    let out = Command::new(env!("CARGO_BIN_EXE_field"))
        .args(["up", "-d", "--listen", &listen])
        .env(LABEL_ENV, &sandbox.label)
        .env(HOME_ENV, &real_home)
        .output()
        .await
        .unwrap();
    assert!(!out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("本当の HOME"),
        "{}",
        text(&out)
    );
    // 何も置いていない
    assert_eq!(std::fs::read_dir(&sandbox.home).unwrap().count(), 0);
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn lifecycle_is_refused_without_launchd_but_ps_still_reports() {
    let sandbox = Sandbox::new("nolaunchd");
    let listen = sandbox.addr.to_string();
    for args in [
        vec!["up", "-d", "--listen", listen.as_str()],
        vec!["down"],
        vec!["remove"],
        vec!["rm"],
    ] {
        let out = sandbox.field(&args).await;
        assert!(!out.status.success(), "{args:?}: {}", text(&out));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("macOS の launchd だけ"),
            "{args:?}: {}",
            text(&out)
        );
    }
    let out = sandbox.field(&["ps", "--connect", &listen]).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(stdout(&out).contains("field: stopped"), "{}", text(&out));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn up_detached_ps_down_up_remove() {
    use std::time::Duration;

    use serde_json::json;

    use field::client::FieldSlave;
    use field::core::FieldKey;

    let sandbox = Sandbox::new("life");
    let listen = sandbox.addr.to_string();
    let hq = FieldKey::parse("~hq").unwrap();

    // up -d: 常駐して、入れるのを確かめてから exit 0 で返る
    let out = sandbox
        .field(&["up", "-d", "--listen", &listen, "--set", "light=0.8"])
        .await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(stdout(&out).contains("常駐した: ~hq"), "{}", text(&out));
    assert!(sandbox.bin().is_file());
    assert!(sandbox.plist().is_file());
    assert!(sandbox.is_loaded());

    // 常駐した field に QUIC で入れて、頼みも通る
    let slave = FieldSlave::join(sandbox.addr, &hq)
        .await
        .expect("常駐した ~hq に入れない");
    assert_eq!(slave.get("light").map(|s| s.value()), Some(json!(0.8)));
    let confirmed = slave.set("camera", json!("wide")).await.unwrap();
    assert_eq!(confirmed.value(), json!("wide"));
    slave.leave().await;

    // ps: running（`--field` なしでも、一覧を聞いて ~hq を表示する）
    let out = sandbox.field(&["ps", "--connect", &listen]).await;
    assert!(out.status.success(), "{}", text(&out));
    let ps = stdout(&out);
    assert!(ps.contains("launchd: running"), "{}", text(&out));
    assert!(ps.contains("field: running — ~hq"), "{}", text(&out));
    assert!(ps.contains("要素 2 個"), "{}", text(&out));

    // down: 止まり、plist は外れ、実行ファイルとログは残る
    let out = sandbox.field(&["down"]).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(stdout(&out).contains("止めた"), "{}", text(&out));
    assert!(!sandbox.is_loaded());
    assert!(!sandbox.plist().exists());
    assert!(sandbox.bin().is_file());
    assert!(sandbox.log().is_file());
    let joined =
        tokio::time::timeout(Duration::from_secs(3), FieldSlave::join(sandbox.addr, &hq)).await;
    assert!(!matches!(joined, Ok(Ok(_))), "down の後も入れてしまう");

    // ps: stopped でも exit 0
    let out = sandbox.field(&["ps", "--connect", &listen]).await;
    assert!(out.status.success(), "{}", text(&out));
    let ps = stdout(&out);
    assert!(ps.contains("field: stopped"), "{}", text(&out));
    assert!(ps.contains("launchd: 載っていない"), "{}", text(&out));

    // down は何度でも（冪等）
    let out = sandbox.field(&["down"]).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(stdout(&out).contains("動いていない"), "{}", text(&out));

    // もう一度 up -d（退避した実行ファイルは差し替わる）
    let out = sandbox.field(&["up", "-d", "--listen", &listen]).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(sandbox.is_loaded());

    // remove（rm）: 止めて、plist・実行ファイル・ログを全部消す
    let out = sandbox.field(&["rm"]).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(!sandbox.is_loaded());
    assert!(!sandbox.plist().exists());
    assert!(!sandbox.data_dir().exists());
    assert!(!sandbox.log().exists());

    // remove も冪等
    let out = sandbox.field(&["remove"]).await;
    assert!(out.status.success(), "{}", text(&out));
}

/// 認可あり: `join_token` が手元に無くても、起きたことを確かめて返る
#[cfg(target_os = "macos")]
#[tokio::test]
async fn up_detached_with_jwks_on_a_wildcard_address() {
    let issuer = common::Issuer::new("k1");
    let sandbox = Sandbox::new("jwks");
    let jwks = sandbox.home.join("hub jwks.json");
    std::fs::write(&jwks, issuer.jwks()).unwrap();
    let port = sandbox.addr.port();
    let listen = format!("[::]:{port}");
    // 常駐には、余計な部分を除いた絶対パスで渡る
    let detour = sandbox.home.join("./hub jwks.json");
    let up = [
        "up",
        "-d",
        "--listen",
        &listen,
        "--jwks",
        detour.to_str().unwrap(),
    ];

    // 前からポートを持っている別の field を、起きたと見誤らない
    let mut other = Command::new(env!("CARGO_BIN_EXE_field"))
        .args(&up[..1])
        .args(&up[2..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let connect = format!("[::1]:{port}");
    let running = "field: running（認可あり — 状態を見るには --token が要る） — ~hq";
    for _ in 0..50 {
        let out = sandbox.field(&["ps", "--connect", &connect]).await;
        if stdout(&out).contains(running) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let out = sandbox.field(&up).await;
    assert!(!out.status.success(), "{}", text(&out));
    assert!(!sandbox.is_loaded() && !sandbox.plist().exists());
    other.kill().await.unwrap();

    let out = sandbox.field(&up).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        stdout(&out).contains("常駐した: ~hq（認可あり、"),
        "{}",
        text(&out)
    );
    let plist = std::fs::read_to_string(sandbox.plist()).unwrap();
    assert!(
        plist.contains(&format!("<string>{}</string>", jwks.display())),
        "{plist}"
    );

    let out = sandbox.field(&["ps", "--connect", &connect]).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(stdout(&out).contains(running), "{}", text(&out));
    let token = issuer.admit("~hq", "audience", "usr_alice");
    let out = sandbox
        .field(&["ps", "--connect", &connect, "--token", &token])
        .await;
    assert!(
        stdout(&out).contains("field: running — ~hq（"),
        "{}",
        text(&out)
    );

    let out = sandbox.field(&["remove"]).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(!sandbox.is_loaded());
}
