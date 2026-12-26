//! 常駐のライフサイクル（Compose 風）: `field up -d` / `field ps` / `field down` / `field remove`。
//!
//! 置き場と plist の計算は `field::service`。ここは引数を確かめ、launchd を呼び、結果を表示する。
//! launchd があるのは macOS だけ。ほかの OS では `up -d` / `down` / `remove` は断り、
//! `ps` は QUIC で入れるかだけを見る。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};

use field::client::{FieldSlave, JoinError};
use field::core::FieldKey;
use field::service::{ServicePaths, isolation_problems, program_arguments};

use super::{PlaceArg, listen_policy, parse_initial};

/// `ps` が入れるかを待つ長さ（止まっていれば、すぐ断られるか、ここで諦める）
const JOIN_PATIENCE: Duration = Duration::from_secs(3);

/// launchd が無い OS での断り
#[cfg(not(target_os = "macos"))]
const UNSUPPORTED: &str = "常駐（up -d / down / remove）は macOS の launchd だけ。\
     ほかの OS では、フォアグラウンドの `field up` を systemd などで動かす";

/// `field up -d`: 確かめてから、LaunchAgent で常駐させる
pub async fn up(
    keys: Vec<FieldKey>,
    place: PlaceArg,
    listen: SocketAddr,
    jwks: Option<PathBuf>,
    initial: Vec<String>,
) -> anyhow::Result<()> {
    // 常駐させる前に、JWKS が読めることをここで確かめる
    listen_policy(listen, jwks.as_deref())?;
    let jwks = jwks
        .map(|path| -> anyhow::Result<String> {
            path.canonicalize()?
                .into_os_string()
                .into_string()
                .map_err(|path| anyhow::anyhow!("UTF-8 でないパスは使えない: {path:?}"))
        })
        .transpose()
        .context("--jwks の場所が分からない")?;
    if listen.port() == 0 {
        bail!("-d では --listen にポート 0 は使えない（どこで待ち受けたか確かめられない）");
    }
    for pair in &initial {
        parse_initial(pair, &keys)?;
    }
    let paths = ServicePaths::from_env()?;
    let real_home = std::env::var_os("HOME").map(PathBuf::from);
    let problems = isolation_problems(&paths, real_home.as_deref(), listen);
    if !problems.is_empty() {
        bail!(
            "試験用ラベルが本番に触れる:\n  - {}",
            problems.join("\n  - ")
        );
    }
    let args = program_arguments(
        &paths.bin_path(),
        listen,
        jwks.as_deref(),
        place.as_arg(),
        &keys,
        &initial,
    );
    start(&paths, &args, &keys[0], listen, jwks.is_some()).await
}

#[cfg(target_os = "macos")]
async fn start(
    paths: &ServicePaths,
    args: &[String],
    first: &FieldKey,
    listen: SocketAddr,
    authorized: bool,
) -> anyhow::Result<()> {
    mac::start(paths, args, first, listen, authorized).await
}

#[cfg(not(target_os = "macos"))]
async fn start(
    _paths: &ServicePaths,
    _args: &[String],
    _first: &FieldKey,
    _listen: SocketAddr,
    _authorized: bool,
) -> anyhow::Result<()> {
    bail!(UNSUPPORTED)
}

/// `field ps`: 常駐の様子と、QUIC で入れるか。止まっていても exit 0。
/// field を指さなければ、つなぐ先に一覧を聞いて、置いてある field を全部表示する
pub async fn ps(
    key: Option<FieldKey>,
    connect: SocketAddr,
    token: Option<&str>,
) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    match ServicePaths::from_env() {
        Ok(paths) => mac::print_service(&paths),
        Err(error) => println!("常駐: 置き場が分からない（{error:#}）"),
    }
    #[cfg(not(target_os = "macos"))]
    println!("常駐: launchd は macOS だけ。QUIC で入れるかだけを見る");

    if !connect.ip().is_loopback() {
        // 証明書を検証しないクライアントなので、つなげない。止まっているのとは違う
        println!(
            "field: 分からない — {connect} は loopback でないので、このコマンドからはつなげない"
        );
        return Ok(());
    }

    let keys = match key {
        Some(key) => vec![key],
        None => match tokio::time::timeout(JOIN_PATIENCE, FieldSlave::list(connect)).await {
            Ok(Ok(keys)) if keys.is_empty() => {
                println!("field: stopped — {connect} に動いている field が無い");
                return Ok(());
            }
            Ok(Ok(keys)) => keys,
            Ok(Err(error)) => {
                println!("field: stopped — {connect} に動いている field を聞けない（{error}）");
                return Ok(());
            }
            Err(_) => {
                println!("field: stopped — {connect} から返事が無い");
                return Ok(());
            }
        },
    };
    for key in &keys {
        print_field(key, connect, token).await;
    }
    Ok(())
}

/// field 1 つに入って様子を表示し、すぐ出ていく。認可で断られたら、中は見えないが動いてはいる
async fn print_field(key: &FieldKey, connect: SocketAddr, token: Option<&str>) {
    let joining = FieldSlave::join_with_token(connect, key, token);
    match tokio::time::timeout(JOIN_PATIENCE, joining).await {
        Ok(Ok(slave)) => {
            let info = slave.info().clone();
            let slots = slave.snapshot().slots.len();
            slave.leave().await;
            println!(
                "field: running — {}（場所 {:?}、代 {}、要素 {slots} 個、{connect}）",
                FieldKey::new(info.owner, info.name),
                info.place,
                info.life
            );
        }
        Ok(Err(JoinError::Refused(reason))) if reason == "unauthorized" => {
            // 認可は field を引く前に断るので、置いてあるかどうかは一覧で確かめる
            match tokio::time::timeout(JOIN_PATIENCE, FieldSlave::list(connect)).await {
                Ok(Ok(keys)) if !keys.contains(key) => {
                    println!("field: stopped — {connect} に {key} は無い")
                }
                _ => println!(
                    "field: running（認可あり — 状態を見るには --token が要る） — {key}（{connect}）"
                ),
            }
        }
        Ok(Err(error)) => println!("field: stopped — {connect} の {key} に入れない（{error}）"),
        Err(_) => println!("field: stopped — {connect} から返事が無い"),
    }
}

/// `field down`: 止めて LaunchAgent を外す。退避した実行ファイルとログは残す
pub fn down() -> anyhow::Result<()> {
    let paths = ServicePaths::from_env()?;
    #[cfg(target_os = "macos")]
    {
        mac::stop(&paths)?;
        println!(
            "残した: {}（次の `field up -d` はビルドなしで起きる）",
            paths.bin_path().display()
        );
        println!("残した: {}", paths.log_path().display());
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = paths;
        bail!(UNSUPPORTED)
    }
}

/// `field remove`: `down` に加えて、退避した実行ファイルとログも消す
pub fn remove() -> anyhow::Result<()> {
    let paths = ServicePaths::from_env()?;
    #[cfg(target_os = "macos")]
    {
        mac::stop(&paths)?;
        mac::remove_leftovers(&paths)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = paths;
        bail!(UNSUPPORTED)
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::net::SocketAddr;
    use std::path::Path;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use anyhow::{Context, bail};

    use field::client::FieldSlave;
    use field::core::FieldKey;
    use field::service::{ServicePaths, connect_addr, install_binary, launchd, log_tail};

    /// 起こしてから、入れるようになるまで待つ長さ
    const READY_PATIENCE: Duration = Duration::from_secs(10);
    /// 入れるか 1 回試す長さ
    const TRY_PATIENCE: Duration = Duration::from_secs(2);

    pub async fn start(
        paths: &ServicePaths,
        args: &[String],
        first: &FieldKey,
        listen: SocketAddr,
        authorized: bool,
    ) -> anyhow::Result<()> {
        let uid = launchd::uid()?;
        let exe = std::env::current_exe().context("自分の実行ファイルが分からない")?;
        if install_binary(&exe, &paths.bin_path())? {
            println!(
                "退避した: {} → {}",
                exe.display(),
                paths.bin_path().display()
            );
        }
        let log = paths.log_path();
        if let Some(dir) = log.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("{} を作れない", dir.display()))?;
        }
        // 前の常駐を降ろしてから plist を差し替える（降ろせなければ、前の plist と常駐はそのまま）
        if let Some(pid) = launchd::bootout(paths, uid)? {
            println!("前の常駐を降ろした（pid {}）", show_pid(pid));
        }
        launchd::write_plist(paths, args)?;

        let since = now_ms()?;
        let started = async {
            launchd::bootstrap(paths, uid)?;
            wait_ready(paths, uid, READY_PATIENCE, async |pid| {
                if authorized {
                    try_listed(pid, first, listen).await
                } else {
                    try_joined(first, listen, since).await
                }
            })
            .await
        };
        match started.await {
            Ok((seen, pid)) => {
                println!("常駐した: {first}（{seen}、待ち受け {listen}、pid {pid}）");
                let connect = connect_addr(listen);
                if connect.ip().is_loopback() {
                    println!("様子を見る: field ps --connect '{connect}'");
                }
                println!(
                    "LaunchAgent: {}（{}）",
                    paths.label(),
                    paths.plist_path().display()
                );
                println!("ログ: {}", log.display());
                Ok(())
            }
            Err(error) => {
                // 起きないまま載せておくと、異常終了のたびに起こし直され、次のログインでも起きる
                let _ = launchd::bootout(paths, uid);
                let _ = launchd::remove_file(&paths.plist_path());
                bail!(
                    "{error:#}\n（LaunchAgent は外した）\nログの最後（{}）:\n{}",
                    log.display(),
                    log_tail(&log, 20)
                )
            }
        }
    }

    /// launchd の job が走り、その pid について `check` が通るまで待つ。
    /// `check` は、通れば表示する様子を、まだなら理由を返す
    async fn wait_ready(
        paths: &ServicePaths,
        uid: u32,
        patience: Duration,
        check: impl AsyncFn(u32) -> Result<String, String>,
    ) -> anyhow::Result<(String, u32)> {
        let deadline = Instant::now() + patience;
        let mut last = String::from("launchd の job がまだ走っていない");
        while Instant::now() < deadline {
            if let Some(pid) = launchd::print(paths, uid).and_then(|job| job.pid) {
                match check(pid).await {
                    Ok(seen) => return Ok((seen, pid)),
                    Err(reason) => last = reason,
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        bail!("{} 秒待っても起きない: {last}", patience.as_secs())
    }

    /// 認可なし: 起こした field に QUIC で入れるか。
    /// 前から待ち受けている別の `field up` に入って「起きた」と見誤らないよう、
    /// 代（起動した時刻）が `since` より後であることも確かめる
    async fn try_joined(key: &FieldKey, listen: SocketAddr, since: u64) -> Result<String, String> {
        match tokio::time::timeout(TRY_PATIENCE, FieldSlave::join(listen, key)).await {
            Ok(Ok(slave)) => {
                let info = slave.info().clone();
                slave.leave().await;
                if info.life < since {
                    return Err(format!(
                        "{listen} で待ち受けているのは前からある別の field（代 {}）",
                        info.life
                    ));
                }
                Ok(format!("場所 {:?}、代 {}", info.place, info.life))
            }
            Ok(Err(error)) => Err(format!("{listen} の {key} に入れない（{error}）")),
            Err(_) => Err(format!("{listen} から返事が無い")),
        }
    }

    /// 認可あり: `join_token` が手元に無くても確かめられるよう、入らずに一覧（`List`）を聞く。
    /// 一覧からは代が分からないので、前からある別の field と見誤らないよう、
    /// ポートを持っているのが起こした job（`pid`）であることを先に確かめる
    async fn try_listed(pid: u32, key: &FieldKey, listen: SocketAddr) -> Result<String, String> {
        if !launchd::holds_udp_port(pid, listen.port()) {
            return Err(format!("pid {pid} がまだ {listen} で待ち受けていない"));
        }
        let connect = connect_addr(listen);
        if !connect.ip().is_loopback() {
            // クライアントは証明書を検証しないので、loopback にしかつなげない
            return Ok("認可あり、一覧は loopback でないので確かめていない".into());
        }
        match tokio::time::timeout(TRY_PATIENCE, FieldSlave::list(connect)).await {
            Ok(Ok(keys)) if keys.contains(key) => Ok("認可あり".into()),
            Ok(Ok(_)) => Err(format!("{connect} の一覧に {key} が無い")),
            Ok(Err(error)) => Err(format!("{connect} に一覧を聞けない（{error}）")),
            Err(_) => Err(format!("{connect} から返事が無い")),
        }
    }

    fn now_ms() -> anyhow::Result<u64> {
        Ok(SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("時計が UNIX epoch より前")?
            .as_millis() as u64)
    }

    fn show_pid(pid: Option<u32>) -> String {
        pid.map(|pid| pid.to_string())
            .unwrap_or_else(|| "なし".to_string())
    }

    fn presence(path: &Path) -> &'static str {
        if path.exists() { "あり" } else { "なし" }
    }

    /// LaunchAgent・launchd・退避した実行ファイル・ログ
    pub fn print_service(paths: &ServicePaths) {
        println!(
            "LaunchAgent: {}（plist {}: {}）",
            paths.label(),
            presence(&paths.plist_path()),
            paths.plist_path().display()
        );
        match launchd::uid() {
            Ok(uid) => match launchd::print(paths, uid) {
                Some(job) if job.is_running() => {
                    println!("launchd: running（pid {}）", show_pid(job.pid))
                }
                Some(job) => println!(
                    "launchd: 載っているが走っていない（{}、前の終わり方 {}）",
                    job.state.as_deref().unwrap_or("?"),
                    job.last_exit.as_deref().unwrap_or("?")
                ),
                None => println!("launchd: 載っていない"),
            },
            Err(error) => println!("launchd: 分からない（{error:#}）"),
        }
        println!(
            "実行ファイル: {}（{}）",
            paths.bin_path().display(),
            presence(&paths.bin_path())
        );
        println!(
            "ログ: {}（{}）",
            paths.log_path().display(),
            presence(&paths.log_path())
        );
    }

    /// launchd から降ろし（SIGTERM）、plist を外す。どちらも無ければ何もしない
    pub fn stop(paths: &ServicePaths) -> anyhow::Result<()> {
        let uid = launchd::uid()?;
        match launchd::bootout(paths, uid)? {
            Some(pid) => println!("止めた: {}（pid {}）", paths.label(), show_pid(pid)),
            None => println!("動いていない: {}", paths.label()),
        }
        let plist = paths.plist_path();
        if launchd::remove_file(&plist)? {
            println!("外した: {}", plist.display());
        }
        Ok(())
    }

    /// 退避した実行ファイル（の置き場ごと）とログを消す
    pub fn remove_leftovers(paths: &ServicePaths) -> anyhow::Result<()> {
        let data = paths.data_dir();
        if launchd::remove_dir(&data)? {
            println!("消した: {}", data.display());
        }
        let log = paths.log_path();
        if launchd::remove_file(&log)? {
            println!("消した: {}", log.display());
        }
        Ok(())
    }
}
