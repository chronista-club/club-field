//! `field` コマンド。
//!
//! - `field up`    自分の field を持つ（動かし始める）。標準入力の `<要素> <値>` で要素を置き換える
//! - `field relay` 動いている field（または中継）に入り、中継として下流を待ち受ける
//! - `field watch` 動いている field に入り、手元の Slave の変動を表示する（確かめ用）
//! - `field set`   動いている field に入り、要素の置き換えを頼む（確かめ用）
//! - `field up -d` field を launchd の LaunchAgent で常駐させて、すぐ返る（macOS）
//! - `field ps`    常駐の様子（LaunchAgent・pid・退避した実行ファイル・ログ・QUIC で入れるか）
//! - `field down`  常駐を止めて LaunchAgent を外す（退避した実行ファイルとログは残す）
//! - `field remove`（`rm`）`down` に加えて、退避した実行ファイルとログも消す
//!
//! field は `--field <TARGET>` で指す。`<TARGET>` は正規のアドレス
//! `~<name>`（手元の field。持ち主は空）か `@<owner>~<name>`。
//! シェルでは引用符で囲む（`--field '~studio'`。囲まないと、シェルが `~studio` をホームディレクトリとして開こうとする）。
//! 旧い `--owner <owner> --name <name>` も使える（`--owner` を省くと手元の field）。
//! 引数なしの `field up` は、`~hq` を `[::1]:7879` で動かす（どの field を開くかの正本はここ）。
//!
//! `watch` / `set` / `relay` / `ps` は field の名前を持たない。`--field` を省くと、つなぐ先に
//! 一覧（presence の `List`）を聞いて、1 つならそれに入る（`ps` は全部を表示する）。
//! 無い・複数なら、一覧を添えて断る。
//!
//! `watch` / `set` / `relay` のつなぐ先は、field でも中継でもよい（同じ受け答えをする）。
//!
//! 待ち受けは、認可が無ければ自分のマシンの中（loopback）だけ。`up` / `relay` に `--jwks <PATH>`
//! （Chronista Hub の公開鍵）を渡すと、入る人に `join_token` を求め、外から届くアドレスでも待ち受けられる。
//! 入る側（`watch` / `set` / `ps` と、`relay` の上流）は `--token <JWT>`（か環境変数 `CLUB_FIELD_JOIN_TOKEN`）で見せる。
//!
//! 値は JSON として読む。JSON として読めなければ文字列として扱う
//! （`0.8` は数、`true` は真偽値、`calm` は文字列 `"calm"`）。
//!
//! `up` / `relay` / `watch` は Ctrl-C（SIGINT）でも SIGTERM でも、field を止めてから終わる
//! （launchd などで常駐させたとき）。標準入力が閉じても（`< /dev/null`）終わらない。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};

use field::auth::{AuthPolicy, JwksStore};
use field::client::FieldSlave;
use field::core::{FieldKey, FieldKeyError, Place};
use field::host::Host;
use field::protocol::FieldServer;
use field::runtime::FieldHandle;
use field::sync::{SlotUpdate, Subscription};

mod daemon;

/// 待ち受け先の既定（Ladyland の既定・lnx-server.toml と揃える）
const DEFAULT_ADDR: &str = "[::1]:7879";

/// `--field` を省いたとき、つなぐ先に一覧を聞いて待つ長さ（誰も待ち受けていなければ、ここで諦める）
const LIST_PATIENCE: Duration = Duration::from_secs(3);

/// 認可のある入口で待ち受けたときの 1 行
const AUTHORIZED: &str = "認可あり: 入るには join_token が要る";

/// `up` / `relay` が変動を表示する 1 行の長さの上限（文字）
const LOG_LINE_CHARS: usize = 300;

/// `up` で field を指さなかったときに動かすもの（手元の hq）。
/// 入る側（`watch` / `set` / `relay` / `ps`）は既定を持たず、つなぐ先に一覧を聞く
const DEFAULT_FIELD: &str = "~hq";

#[derive(Parser)]
#[command(name = "field", version, about = "Chronista Club の field を動かす")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 自分の field を持つ（動かし始める）。標準入力の `<要素> <値>` で要素を置き換える。
    /// Ctrl-C か SIGTERM で止まる
    Up {
        #[command(flatten)]
        target: UpTarget,
        /// field が住む場所
        #[arg(long, value_enum, default_value_t = PlaceArg::Local)]
        place: PlaceArg,
        /// 待ち受け先。`--jwks` が無ければ、自分のマシンの中（loopback）だけ
        #[arg(long, default_value = DEFAULT_ADDR)]
        listen: SocketAddr,
        #[command(flatten)]
        jwks: JwksArg,
        /// 初めに置く要素（`<要素>=<値>`、何度でも）。
        /// field が複数なら `"<TARGET> <要素>=<値>"`
        #[arg(long = "set", value_name = "SLOT=VALUE")]
        initial: Vec<String>,
        /// launchd の LaunchAgent で常駐させて、入れるのを確かめたらすぐ返る（macOS）。
        /// 実行ファイルは ~/.local/share/club-field/bin/field に退避して、それを動かす
        #[arg(short = 'd', long)]
        detach: bool,
    },
    /// 常駐（`field up -d`）の様子を表示する。動いていても止まっていても exit 0
    Ps {
        #[command(flatten)]
        target: Target,
        /// つなぐ先
        #[arg(long, default_value = DEFAULT_ADDR)]
        connect: SocketAddr,
        #[command(flatten)]
        token: TokenArg,
    },
    /// 常駐を止めて（SIGTERM）、LaunchAgent を外す。退避した実行ファイルとログは残す（次の `up -d` がすぐ起きる）
    Down,
    /// `down` に加えて、退避した実行ファイル（~/.local/share/club-field）とログも消す
    #[command(visible_alias = "rm")]
    Remove,
    /// 動いている field（または中継）に入り、中継として下流を待ち受ける。Ctrl-C か SIGTERM で止まる
    Relay {
        #[command(flatten)]
        target: Target,
        /// 上流（field、または別の中継）
        #[arg(long, default_value = DEFAULT_ADDR)]
        connect: SocketAddr,
        /// 待ち受け先（例: `[::1]:7881`）。上流と同じマシンで動かすことが多いので、既定は置かない。
        /// ポート 0 なら空いているポートを使う。`--jwks` が無ければ、loopback だけ
        #[arg(long)]
        listen: SocketAddr,
        /// 下流に求める認可（上流に見せるのは `--token`）
        #[command(flatten)]
        jwks: JwksArg,
        #[command(flatten)]
        token: TokenArg,
    },
    /// 動いている field に入り、手元の Slave の変動を表示する（確かめ用）
    Watch {
        #[command(flatten)]
        target: Target,
        /// つなぐ先
        #[arg(long, default_value = DEFAULT_ADDR)]
        connect: SocketAddr,
        #[command(flatten)]
        token: TokenArg,
    },
    /// 動いている field に入り、要素の置き換えを頼む（確かめ用）
    Set {
        #[command(flatten)]
        target: Target,
        /// つなぐ先
        #[arg(long, default_value = DEFAULT_ADDR)]
        connect: SocketAddr,
        #[command(flatten)]
        token: TokenArg,
        /// 要素の名前
        slot: String,
        /// 値（JSON。読めなければ文字列）
        value: String,
    },
}

/// 待ち受ける側の認可（`up` / `relay`）
#[derive(Args)]
struct JwksArg {
    /// Chronista Hub の公開鍵（JWK Set の JSON ファイル）。渡すと、入る人に join_token を求める。
    /// 外から届くアドレスで待ち受けるには必須。読むのは起動のときだけ
    #[arg(long, value_name = "PATH")]
    jwks: Option<PathBuf>,
}

/// 入る側の入場券（`watch` / `set` / `ps` と、`relay` の上流）
#[derive(Args)]
struct TokenArg {
    /// 認可のある入口に見せる join_token。引数はほかのプロセスから見えるので、環境変数で渡すほうがよい
    #[arg(
        long,
        value_name = "JWT",
        env = "CLUB_FIELD_JOIN_TOKEN",
        hide_env_values = true
    )]
    token: Option<String>,
}

impl TokenArg {
    /// 空（`CLUB_FIELD_JOIN_TOKEN=`）は、無いのと同じ
    fn get(&self) -> Option<&str> {
        self.token.as_deref().filter(|token| !token.is_empty())
    }
}

/// つなぐ field 1 つ（`watch` / `set` / `relay` / `ps`）
#[derive(Args)]
struct Target {
    /// field（`~<name>` か `@<owner>~<name>`。シェルでは `'~studio'` のように引用符で囲む）。省くと、つなぐ先に一覧を聞いて決める
    #[arg(long = "field", value_name = "TARGET", conflicts_with_all = ["owner", "name"])]
    field: Option<FieldKey>,
    /// 持ち主（旧い指定。`--name` と組む）
    #[arg(long, requires = "name")]
    owner: Option<String>,
    /// field の名前（旧い指定。`--owner` を省くと手元の field `~<name>`）
    #[arg(long)]
    name: Option<String>,
}

impl Target {
    /// 指された field。指されなければ `None`（つなぐ先に一覧を聞く）
    fn resolve(self) -> anyhow::Result<Option<FieldKey>> {
        match self.field {
            Some(key) => Ok(Some(key)),
            None => legacy_key(self.owner, self.name),
        }
    }
}

/// 入る先を決める: 指されていればそれ。指されていなければ、つなぐ先に一覧を聞いて選ぶ
async fn pick(key: Option<FieldKey>, connect: SocketAddr) -> anyhow::Result<FieldKey> {
    if let Some(key) = key {
        return Ok(key);
    }
    let fields = match tokio::time::timeout(LIST_PATIENCE, FieldSlave::list(connect)).await {
        Ok(listed) => listed.map_err(anyhow::Error::from),
        Err(_) => Err(anyhow::anyhow!(
            "{} 秒待っても返事が無い",
            LIST_PATIENCE.as_secs()
        )),
    }
    .with_context(|| {
        format!("{connect} に動いている field を聞けない（--field <TARGET> で指すこともできる）")
    })?;
    choose(connect, fields)
}

/// 一覧から 1 つ選ぶ: 1 つならそれ。無い・複数なら、分かるように断る
fn choose(connect: SocketAddr, fields: Vec<FieldKey>) -> anyhow::Result<FieldKey> {
    match <[FieldKey; 1]>::try_from(fields) {
        Ok([only]) => Ok(only),
        Err(fields) if fields.is_empty() => bail!("{connect} に動いている field が無い"),
        Err(fields) => bail!(
            "{connect} には複数の field が動いている（{}）。--field <TARGET> で選んでください",
            names(&fields)
        ),
    }
}

/// 動かす field（`up`）。`--field` は何度でも（1 つのプロセスで複数の field を動かす）
#[derive(Args)]
struct UpTarget {
    /// 動かす field（`~<name>` か `@<owner>~<name>`、何度でも。シェルでは `'~studio'` のように引用符で囲む）。省くと `~hq`
    #[arg(long = "field", value_name = "TARGET", conflicts_with_all = ["owner", "name"])]
    fields: Vec<FieldKey>,
    /// 持ち主（旧い指定。`--name` と組む）
    #[arg(long, requires = "name")]
    owner: Option<String>,
    /// field の名前（持ち主の中で一意。旧い指定。`--owner` を省くと手元の field `~<name>`）
    #[arg(long)]
    name: Option<String>,
}

impl UpTarget {
    fn resolve(self) -> anyhow::Result<Vec<FieldKey>> {
        if self.fields.is_empty() {
            return Ok(vec![
                legacy_key(self.owner, self.name)?.unwrap_or_else(default_field),
            ]);
        }
        for (i, key) in self.fields.iter().enumerate() {
            if self.fields[..i].contains(key) {
                bail!("--field {key} が 2 回ある");
            }
        }
        Ok(self.fields)
    }
}

/// 旧い指定（`--owner` + `--name`）から鍵を作る。`--name` が無ければ指定なし。
/// `--owner` だけの指定は clap が弾く（`requires = "name"`）
fn legacy_key(owner: Option<String>, name: Option<String>) -> anyhow::Result<Option<FieldKey>> {
    let Some(name) = name else {
        return Ok(None);
    };
    let key = FieldKey::new(owner.unwrap_or_default(), name);
    key.check().with_context(|| {
        format!(
            "--owner {:?} --name {:?} は field の鍵にならない",
            key.owner, key.name
        )
    })?;
    Ok(Some(key))
}

fn default_field() -> FieldKey {
    FieldKey::parse(DEFAULT_FIELD).expect("既定の field のアドレスが正しくない")
}

#[derive(Clone, Copy, ValueEnum)]
enum PlaceArg {
    Local,
    Cloud,
}

impl PlaceArg {
    /// 引数での綴り（`--place local`）
    fn as_arg(self) -> &'static str {
        match self {
            PlaceArg::Local => "local",
            PlaceArg::Cloud => "cloud",
        }
    }
}

impl From<PlaceArg> for Place {
    fn from(place: PlaceArg) -> Self {
        match place {
            PlaceArg::Local => Place::Local,
            PlaceArg::Cloud => Place::Cloud,
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_writer(std::io::stderr)
        .init();

    match Cli::parse().command {
        Command::Up {
            target,
            place,
            listen,
            jwks,
            initial,
            detach: false,
        } => {
            let auth = listen_policy(listen, jwks.jwks.as_deref())?;
            up(target.resolve()?, place.into(), listen, auth, initial).await
        }
        Command::Up {
            target,
            place,
            listen,
            jwks,
            initial,
            detach: true,
        } => daemon::up(target.resolve()?, place, listen, jwks.jwks, initial).await,
        Command::Ps {
            target,
            connect,
            token,
        } => daemon::ps(target.resolve()?, connect, token.get()).await,
        Command::Down => daemon::down(),
        Command::Remove => daemon::remove(),
        Command::Relay {
            target,
            connect,
            listen,
            jwks,
            token,
        } => {
            let auth = listen_policy(listen, jwks.jwks.as_deref())?;
            let key = pick(target.resolve()?, connect).await?;
            relay(key, connect, token.get(), listen, auth).await
        }
        Command::Watch {
            target,
            connect,
            token,
        } => {
            let key = pick(target.resolve()?, connect).await?;
            watch(key, connect, token.get()).await
        }
        Command::Set {
            target,
            connect,
            token,
            slot,
            value,
        } => {
            let key = pick(target.resolve()?, connect).await?;
            set(key, connect, token.get(), slot, parse_value(&value)).await
        }
    }
}

/// 止める合図: Ctrl-C（SIGINT）と、Unix では SIGTERM（launchd などが止めるとき）。
/// 受け口は作った時点で置かれる（置く前に届いた SIGTERM でいきなり死なないよう、待ち受けを始める前に作る）
struct Shutdown {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
}

impl Shutdown {
    fn listen() -> anyhow::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Ok(Self {
                interrupt: signal(SignalKind::interrupt()).context("SIGINT を受けられない")?,
                terminate: signal(SignalKind::terminate()).context("SIGTERM を受けられない")?,
            })
        }
        #[cfg(not(unix))]
        Ok(Self {})
    }

    /// どちらかの合図が届くまで待つ（途中で取りやめても合図は失われない）
    async fn wait(&mut self) {
        #[cfg(unix)]
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.terminate.recv() => {}
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// 値は JSON として読む。読めなければ文字列
fn parse_value(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()))
}

fn show(update: &SlotUpdate) -> String {
    show_slot(&update.slot, &update.value(), update.rev)
}

/// 要素 1 つの表示。名前は入った人（観客も）が決めるので、改行や端末の制御文字はそのまま出さない
fn show_slot(slot: &str, value: &Value, rev: u64) -> String {
    let mut name = String::new();
    for c in slot.chars() {
        if c.is_control() {
            name.extend(c.escape_default());
        } else {
            name.push(c);
        }
    }
    format!("{name} = {value}（rev {rev}）")
}

/// 常駐のログに残る 1 行は、長さを抑える
fn shorten(line: String) -> String {
    match line.char_indices().nth(LOG_LINE_CHARS) {
        Some((end, _)) => format!("{}…（{} バイト）", &line[..end], line.len()),
        None => line,
    }
}

/// 入口の決まりを決める: `--jwks` があれば読めることを確かめて認可を付け、無ければ loopback だけを許す
fn listen_policy(listen: SocketAddr, jwks: Option<&Path>) -> anyhow::Result<AuthPolicy> {
    match jwks {
        Some(path) => Ok(AuthPolicy::Jwks(Arc::new(JwksStore::from_file(path)?))),
        None => {
            ensure_loopback(listen)?;
            Ok(AuthPolicy::OpenLocal)
        }
    }
}

/// 認可が無いときの待ち受け先は loopback だけ
fn ensure_loopback(listen: SocketAddr) -> anyhow::Result<()> {
    if !listen.ip().is_loopback() {
        bail!(
            "{listen} は自分のマシンの外から届く。外から届くアドレスで待ち受けるには --jwks <PATH> で認可を有効にする\
             （認可なしで待ち受けられるのは loopback だけ。例: {DEFAULT_ADDR}）"
        );
    }
    Ok(())
}

/// 変動を表示し続ける。配り手が止まったら終わる。`label` があれば行の頭に付ける（field が複数のとき）
async fn print_changes(mut changes: Subscription, label: Option<String>) {
    while let Some(updates) = changes.next().await {
        for line in updates.iter().map(show).map(shorten) {
            match &label {
                Some(label) => println!("{label} {line}"),
                None => println!("{line}"),
            }
        }
    }
}

/// `--set` の 1 つ: `<要素>=<値>`。field が複数なら頭に `<TARGET>` が要る（`"<TARGET> <要素>=<値>"`）。
/// 返すのは、何番めの field か・要素・値
fn parse_initial(pair: &str, keys: &[FieldKey]) -> anyhow::Result<(usize, String, Value)> {
    let (index, assignment) = split_target(pair, keys).with_context(|| {
        format!("--set は <要素>=<値>（field が複数なら \"<TARGET> <要素>=<値>\"）の形で: {pair}")
    })?;
    let (slot, value) = assignment
        .split_once('=')
        .filter(|(slot, _)| !slot.is_empty())
        .with_context(|| format!("--set は <要素>=<値> の形で: {pair}"))?;
    Ok((index, slot.to_string(), parse_value(value)))
}

/// 頭の `<TARGET>`（空白で区切る。アドレスに空白は入らない）を外し、何番めの field かと残りを返す。
///
/// - 頭の語がアドレスとして読めれば `<TARGET>`。動かしていない field なら断る（field が 1 つでも）。
///   1 つのときに付けた `<TARGET>` を、要素の名前と取り違えないため
/// - `#` か `@` で始まり `#` を含む語（旧い記法、Room のアドレス）は、field の形を案内して断る。
///   旧い記法のままのスクリプトが、`#studio` という要素を黙って作ってしまわないため
/// - ほかの読めない語なら `<TARGET>` は無い。field が 1 つならその field、複数なら断る
fn split_target<'a>(text: &'a str, keys: &[FieldKey]) -> anyhow::Result<(usize, &'a str)> {
    let head = text.split_once(char::is_whitespace);
    if let Some((target, rest)) = head {
        match FieldKey::parse(target) {
            Ok(key) => {
                let index = keys
                    .iter()
                    .position(|known| *known == key)
                    .with_context(|| format!("{key} は動かしていない"))?;
                return Ok((index, rest.trim_start()));
            }
            Err(error @ FieldKeyError::RoomHash) if target.starts_with(['#', '@']) => {
                return Err(error).with_context(|| format!("{target} は field のアドレスではない"));
            }
            Err(_) => {}
        }
    }
    match (keys.len(), head) {
        (1, _) => Ok((0, text)),
        (_, Some((target, _))) => {
            bail!("{target} は field のアドレス（~<name> / @<owner>~<name>）ではない")
        }
        (_, None) => {
            bail!("field が複数のときは、頭に <TARGET>（~<name> / @<owner>~<name>）が要る")
        }
    }
}

/// 標準入力の 1 行: `<要素> <値>`。field が複数なら頭に `<TARGET>` が要る（`<TARGET> <要素> <値>`）。
/// 空行は `None`
fn parse_line(line: &str, keys: &[FieldKey]) -> anyhow::Result<Option<(usize, String, Value)>> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let (index, rest) = split_target(line, keys)
        .context("`<要素> <値>`（field が複数なら `<TARGET> <要素> <値>`）の形で入力する（例: ~studio light 0.8）")?;
    let (slot, value) = rest
        .split_once(char::is_whitespace)
        .context("`<要素> <値>` の形で入力する（例: light 0.8）")?;
    Ok(Some((index, slot.to_string(), parse_value(value.trim()))))
}

fn names(keys: &[FieldKey]) -> String {
    keys.iter()
        .map(FieldKey::canonical)
        .collect::<Vec<_>>()
        .join(", ")
}

async fn up(
    keys: Vec<FieldKey>,
    place: Place,
    listen: SocketAddr,
    auth: AuthPolicy,
    initial: Vec<String>,
) -> anyhow::Result<()> {
    let initial = initial
        .iter()
        .map(|pair| parse_initial(pair, &keys))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let mut shutdown = Shutdown::listen()?;

    // 代 = 起動した時刻。保存なしで、立ち上がり直すたびに必ず大きくなる
    let life = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("時計が UNIX epoch より前")?
        .as_millis() as u64;

    let host = Arc::new(Host::new());
    let fields = keys
        .iter()
        .map(|key| host.create(key.clone(), place, life))
        .collect::<Result<Vec<_>, _>>()?;
    for (index, slot, value) in initial {
        fields[index].set(slot, value).await?;
    }
    let authorized = matches!(auth, AuthPolicy::Jwks(_));
    let server = FieldServer::start_with_auth(host, &listen.to_string(), auth)
        .await
        .with_context(|| format!("{listen} で待ち受けられない"))?;

    // field が複数なら、表示する行の頭に field のアドレスを付ける
    let label = |key: &FieldKey| (keys.len() > 1).then(|| key.canonical());
    println!(
        "field {} を動かしている（場所 {place:?}、代 {life}、待ち受け {}）",
        names(&keys),
        server.local_addr()
    );
    if authorized {
        println!("{AUTHORIZED}");
    }
    for (key, field) in keys.iter().zip(&fields) {
        let indent = label(key)
            .map(|label| format!("{label} "))
            .unwrap_or_default();
        for (slot, state) in field
            .status()
            .await
            .context("field が止まった")?
            .snapshot
            .slots
        {
            let line = shorten(show_slot(&slot, &state.value(), state.rev));
            println!("  {indent}{line}");
        }
    }
    if keys.len() == 1 {
        println!("要素を置き換えるには `<要素> <値>` を入力。止めるには Ctrl-C");
    } else {
        println!("要素を置き換えるには `<TARGET> <要素> <値>` を入力。止めるには Ctrl-C");
    }

    // 誰が置き換えても（手元でも、入っている人からの頼みでも）、変動をここに表示する
    for (key, field) in keys.iter().zip(&fields) {
        let changes = field.observe().await.context("field が止まった")?;
        tokio::spawn(print_changes(changes, label(key)));
    }

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut reading = true;
    loop {
        tokio::select! {
            line = lines.next_line(), if reading => match line {
                Ok(Some(line)) => put_line(&keys, &fields, &line).await,
                // 標準入力が閉じても（launchd・`< /dev/null`）、field は止める合図まで動き続ける
                _ => reading = false,
            },
            _ = shutdown.wait() => break,
        }
    }

    println!();
    println!("止める");
    // 先に field を（全部）止めて、入っていた人に「止まった」を伝えてから、待ち受けをやめる
    for field in &fields {
        field.stop().await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    server.shutdown().await;
    Ok(())
}

/// 標準入力の 1 行で、要素を置き換える
async fn put_line(keys: &[FieldKey], fields: &[FieldHandle], line: &str) {
    match parse_line(line, keys) {
        Ok(None) => {}
        Ok(Some((index, slot, value))) => {
            if let Err(error) = fields[index].set(slot, value).await {
                eprintln!("置き換えられない: {error}");
            }
        }
        Err(error) => eprintln!("{error:#}"),
    }
}

async fn relay(
    key: FieldKey,
    connect: SocketAddr,
    token: Option<&str>,
    listen: SocketAddr,
    auth: AuthPolicy,
) -> anyhow::Result<()> {
    let mut shutdown = Shutdown::listen()?;
    let slave = FieldSlave::join_with_token(connect, &key, token)
        .await
        .with_context(|| format!("{connect} の field {key} に入れない"))?;
    let host = Arc::new(Host::new());
    let relay = host.relay(slave)?;
    let authorized = matches!(auth, AuthPolicy::Jwks(_));
    let server = match FieldServer::start_with_auth(host, &listen.to_string(), auth).await {
        Ok(server) => server,
        Err(error) => {
            relay.stop().await;
            return Err(error.context(format!("{listen} で待ち受けられない")));
        }
    };

    let info = relay.info().clone();
    println!(
        "field {key} を中継している（場所 {:?}、代 {}、上流 {connect}、待ち受け {}）",
        info.place,
        info.life,
        server.local_addr()
    );
    if authorized {
        println!("{AUTHORIZED}");
    }
    if token.is_some() && !authorized {
        println!(
            "注意: --jwks が無いので、このマシンの誰でもトークンなしで演者として入れる（上流にはこの中継の資格で届く）"
        );
    }
    // 中継の手元の状態と、以後の変動（上流から届いたものも、下流の頼みで確定したものも）を表示する
    let changes = relay.observe();
    for (slot, state) in relay.snapshot().map(|s| s.slots).unwrap_or_default() {
        let line = shorten(show_slot(&slot, &state.value(), state.rev));
        println!("  {line}");
    }
    println!("止めるには Ctrl-C");

    // 上流が止まる・切れると、変動の購読が終わる
    let upstream_stopped = match changes {
        Some(changes) => tokio::select! {
            _ = print_changes(changes, None) => true,
            _ = shutdown.wait() => false,
        },
        None => true,
    };
    if upstream_stopped {
        println!("上流が止まった");
    } else {
        println!();
        println!("止める");
    }
    // 上流から出ていき、下流を全員外す（上流が止まったときは、外れ終わっている）。
    // 下流に「止まった」が伝わるのを待ってから、待ち受けをやめる
    relay.stop().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    server.shutdown().await;
    Ok(())
}

async fn watch(key: FieldKey, connect: SocketAddr, token: Option<&str>) -> anyhow::Result<()> {
    let mut shutdown = Shutdown::listen()?;
    let mut slave = FieldSlave::join_with_token(connect, &key, token).await?;
    let info = slave.info().clone();
    println!(
        "入った: {}（場所 {:?}、代 {}）",
        FieldKey::new(info.owner, info.name),
        info.place,
        info.life
    );
    for (slot, state) in slave.snapshot().slots {
        println!("  {}", show_slot(&slot, &state.value(), state.rev));
    }
    loop {
        tokio::select! {
            changed = slave.changed() => match changed {
                Some(updates) => {
                    for update in &updates {
                        println!("{}", show(update));
                    }
                }
                None => {
                    println!("field が止まった");
                    return Ok(());
                }
            },
            _ = shutdown.wait() => {
                slave.leave().await;
                println!();
                println!("出ていった");
                return Ok(());
            }
        }
    }
}

async fn set(
    key: FieldKey,
    connect: SocketAddr,
    token: Option<&str>,
    slot: String,
    value: Value,
) -> anyhow::Result<()> {
    let slave = FieldSlave::join_with_token(connect, &key, token).await?;
    let confirmed = slave.set(&slot, value).await;
    slave.leave().await;
    let confirmed = confirmed.context("置き換えられなかった")?;
    println!("{}", show(&confirmed));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("field").chain(args.iter().copied()))
    }

    fn up_keys(args: &[&str]) -> anyhow::Result<Vec<FieldKey>> {
        match parse(args)?.command {
            Command::Up { target, .. } => target.resolve(),
            _ => unreachable!(),
        }
    }

    fn watch_key(args: &[&str]) -> anyhow::Result<Option<FieldKey>> {
        match parse(args)?.command {
            Command::Watch { target, .. } => target.resolve(),
            _ => unreachable!(),
        }
    }

    fn key(text: &str) -> FieldKey {
        FieldKey::parse(text).unwrap()
    }

    #[test]
    fn up_without_arguments_runs_local_hq_on_7879() {
        let Command::Up { target, listen, .. } = parse(&["up"]).unwrap().command else {
            unreachable!()
        };
        assert_eq!(target.resolve().unwrap(), [key("~hq")]);
        assert_eq!(listen, "[::1]:7879".parse::<SocketAddr>().unwrap());
    }

    #[test]
    fn up_takes_many_fields() {
        assert_eq!(
            up_keys(&[
                "up",
                "--field",
                "~studio",
                "--field",
                "@anycreative~anycreative-hq"
            ])
            .unwrap(),
            [key("~studio"), key("@anycreative~anycreative-hq")]
        );
        assert!(up_keys(&["up", "--field", "~studio", "--field", "~studio"]).is_err());
    }

    #[test]
    fn legacy_owner_and_name_still_work() {
        assert_eq!(
            up_keys(&["up", "--owner", "mako", "--name", "studio"]).unwrap(),
            [key("@mako~studio")]
        );
        assert_eq!(
            watch_key(&["watch", "--owner", "mako", "--name", "studio"]).unwrap(),
            Some(key("@mako~studio"))
        );
        // `--name` だけなら手元の field（`~<name>`）
        assert_eq!(
            up_keys(&["up", "--name", "studio"]).unwrap(),
            [key("~studio")]
        );
        assert_eq!(
            watch_key(&["watch", "--name", "live"]).unwrap(),
            Some(key("~live"))
        );
    }

    #[test]
    fn ambiguous_targets_are_refused() {
        // `--field` と旧い指定は混ぜられない
        assert!(parse(&["up", "--field", "~studio", "--name", "studio"]).is_err());
        assert!(parse(&["up", "--field", "~studio", "--owner", "mako", "--name", "x"]).is_err());
        assert!(parse(&["watch", "--field", "~studio", "--owner", "mako"]).is_err());
        // `--owner` だけでは field を指せない
        assert!(parse(&["up", "--owner", "mako"]).is_err());
        assert!(parse(&["set", "--owner", "mako", "light", "1"]).is_err());
        // 鍵にならない旧い指定・アドレスは弾く
        assert!(up_keys(&["up", "--name", ""]).is_err());
        assert!(up_keys(&["up", "--owner", "@mako", "--name", "studio"]).is_err());
        assert!(parse(&["up", "--field", "studio"]).is_err());
        assert!(parse(&["watch", "--field", "@mako~"]).is_err());
        // `#` は Room の記号。field の形を案内して断る
        for old in ["#hq", "@mako#studio"] {
            let refused = parse(&["watch", "--field", old]).err().unwrap().to_string();
            assert!(refused.contains("`#` は Room の記号"), "{refused}");
        }
        // 全角のチルダは `~` として読む
        assert_eq!(
            watch_key(&["watch", "--field", "@mako〜studio"]).unwrap(),
            Some(key("@mako~studio"))
        );
    }

    #[test]
    fn watch_set_relay_ask_the_endpoint_when_field_is_omitted() {
        // 既定の名前は持たない（つなぐ先に一覧を聞く）
        assert_eq!(watch_key(&["watch"]).unwrap(), None);
        let Command::Set {
            target,
            connect,
            slot,
            value,
            ..
        } = parse(&["set", "light", "0.8"]).unwrap().command
        else {
            unreachable!()
        };
        assert_eq!(target.resolve().unwrap(), None);
        assert_eq!(connect, "[::1]:7879".parse::<SocketAddr>().unwrap());
        assert_eq!((slot.as_str(), value.as_str()), ("light", "0.8"));
        let Command::Relay {
            target, connect, ..
        } = parse(&["relay", "--field", "@mako~studio", "--listen", "[::1]:0"])
            .unwrap()
            .command
        else {
            unreachable!()
        };
        assert_eq!(target.resolve().unwrap(), Some(key("@mako~studio")));
        assert_eq!(connect, "[::1]:7879".parse::<SocketAddr>().unwrap());
        let Command::Relay { target, .. } =
            parse(&["relay", "--listen", "[::1]:0"]).unwrap().command
        else {
            unreachable!()
        };
        assert_eq!(target.resolve().unwrap(), None);
    }

    fn endpoint() -> SocketAddr {
        "[::1]:7879".parse().unwrap()
    }

    #[test]
    fn choose_one_field_from_the_list() {
        assert_eq!(choose(endpoint(), vec![key("~hq")]).unwrap(), key("~hq"));
        assert_eq!(
            choose(endpoint(), vec![key("@mako~live")]).unwrap(),
            key("@mako~live")
        );
    }

    #[test]
    fn choose_refuses_empty_and_many() {
        let none = choose(endpoint(), vec![]).unwrap_err().to_string();
        assert!(
            none.contains("[::1]:7879 に動いている field が無い"),
            "{none}"
        );
        let many = choose(endpoint(), vec![key("~hq"), key("@mako~live")])
            .unwrap_err()
            .to_string();
        assert!(
            many.contains("[::1]:7879 には複数の field が動いている（~hq, @mako~live）"),
            "{many}"
        );
        assert!(many.contains("--field <TARGET> で選んでください"), "{many}");
    }

    #[test]
    fn lifecycle_subcommands_parse() {
        let Command::Up {
            target,
            detach,
            listen,
            ..
        } = parse(&["up", "-d"]).unwrap().command
        else {
            unreachable!()
        };
        assert!(detach);
        assert_eq!(target.resolve().unwrap(), [key("~hq")]);
        assert_eq!(listen, "[::1]:7879".parse::<SocketAddr>().unwrap());
        assert!(matches!(
            parse(&["up", "--detach", "--field", "@mako~live"])
                .unwrap()
                .command,
            Command::Up { detach: true, .. }
        ));
        assert!(matches!(
            parse(&["up"]).unwrap().command,
            Command::Up { detach: false, .. }
        ));

        let Command::Ps {
            target, connect, ..
        } = parse(&["ps"]).unwrap().command
        else {
            unreachable!()
        };
        assert_eq!(target.resolve().unwrap(), None);
        assert_eq!(connect, "[::1]:7879".parse::<SocketAddr>().unwrap());
        let Command::Ps { target, .. } = parse(&["ps", "--owner", "mako", "--name", "studio"])
            .unwrap()
            .command
        else {
            unreachable!()
        };
        assert_eq!(target.resolve().unwrap(), Some(key("@mako~studio")));
        let Command::Ps { target, .. } = parse(&["ps", "--field", "~hq"]).unwrap().command else {
            unreachable!()
        };
        assert_eq!(target.resolve().unwrap(), Some(key("~hq")));

        assert!(matches!(parse(&["down"]).unwrap().command, Command::Down));
        assert!(matches!(
            parse(&["remove"]).unwrap().command,
            Command::Remove
        ));
        assert!(matches!(parse(&["rm"]).unwrap().command, Command::Remove));
        assert!(parse(&["down", "--field", "~studio"]).is_err());
    }

    #[test]
    fn jwks_opens_addresses_outside_loopback() {
        let outside = ["0.0.0.0:7879", "[::]:7879", "192.168.1.5:7879"].map(|a| a.parse().unwrap());
        for listen in outside {
            let refused = listen_policy(listen, None).unwrap_err().to_string();
            assert!(
                refused.contains("--jwks <PATH> で認可を有効にする"),
                "{refused}"
            );
        }
        assert!(matches!(
            listen_policy(endpoint(), None).unwrap(),
            AuthPolicy::OpenLocal
        ));

        let file =
            std::env::temp_dir().join(format!("field-main-jwks-{}.json", std::process::id()));
        // RFC 8037 A.2 の公開鍵
        let jwks = r#"{"keys":[{"kty":"OKP","crv":"Ed25519","x":"11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo"}]}"#;
        std::fs::write(&file, jwks).unwrap();
        for listen in outside.into_iter().chain([endpoint()]) {
            assert!(matches!(
                listen_policy(listen, Some(&file)).unwrap(),
                AuthPolicy::Jwks(_)
            ));
        }
        // 読めない JWKS では、loopback でも待ち受けない（認可なしに落ちない）
        std::fs::write(&file, r#"{"keys":[]}"#).unwrap();
        assert!(listen_policy(endpoint(), Some(&file)).is_err());
        std::fs::remove_file(&file).unwrap();
        assert!(listen_policy(endpoint(), Some(&file)).is_err());
    }

    #[test]
    fn jwks_and_token_arguments_parse() {
        for args in [
            &["up", "--jwks", "hub.json"][..],
            &["up", "-d", "--jwks", "hub.json"],
            &["relay", "--listen", "[::1]:0", "--jwks", "hub.json"],
        ] {
            let (Command::Up { jwks, .. } | Command::Relay { jwks, .. }) =
                parse(args).unwrap().command
            else {
                unreachable!()
            };
            assert_eq!(jwks.jwks.as_deref(), Some(Path::new("hub.json")));
        }
        for args in [
            &["watch", "--token", "a.b.c"][..],
            &["set", "--token", "a.b.c", "light", "1"],
            &["ps", "--token", "a.b.c"],
            &["relay", "--listen", "[::1]:0", "--token", "a.b.c"],
        ] {
            let (Command::Watch { token, .. }
            | Command::Set { token, .. }
            | Command::Ps { token, .. }
            | Command::Relay { token, .. }) = parse(args).unwrap().command
            else {
                unreachable!()
            };
            assert_eq!(token.get(), Some("a.b.c"));
        }
        let empty = TokenArg {
            token: Some(String::new()),
        };
        assert_eq!(empty.get(), None);
        // 入る側は待ち受けないので --jwks は無く、up は入らないので --token は無い
        assert!(parse(&["watch", "--jwks", "hub.json"]).is_err());
        assert!(parse(&["up", "--token", "a.b.c"]).is_err());
    }

    #[test]
    fn shown_slots_cannot_forge_lines() {
        let shown = show_slot(
            "presence.a.x\nlight\u{1b}[2J色",
            &serde_json::json!("a\nb"),
            1,
        );
        assert_eq!(shown, r#"presence.a.x\nlight\u{1b}[2J色 = "a\nb"（rev 1）"#);
        assert_eq!(shorten(shown.clone()), shown);
        let long = shorten("あ".repeat(LOG_LINE_CHARS + 1));
        assert!(long.starts_with(&"あ".repeat(LOG_LINE_CHARS)));
        assert!(long.ends_with("…（903 バイト）"), "{long}");
    }

    #[test]
    fn initial_set_for_one_field() {
        let keys = [key("~studio")];
        assert_eq!(
            parse_initial("light=0.8", &keys).unwrap(),
            (0, "light".into(), serde_json::json!(0.8))
        );
        assert!(parse_initial("=0.8", &keys).is_err());
        assert!(parse_initial("light", &keys).is_err());
        // 1 つのときも `<TARGET>` を付けてよい。要素の名前と取り違えない
        assert_eq!(
            parse_initial("~studio light=0.8", &keys).unwrap(),
            (0, "light".into(), serde_json::json!(0.8))
        );
        assert!(parse_initial("@mako~live camera=wide", &keys).is_err());
    }

    #[test]
    fn initial_set_for_many_fields_names_the_target() {
        let keys = [key("~studio"), key("@mako~live")];
        assert_eq!(
            parse_initial("@mako~live camera=wide", &keys).unwrap(),
            (1, "camera".into(), serde_json::json!("wide"))
        );
        assert!(parse_initial("light=0.8", &keys).is_err());
        assert!(parse_initial("~other light=0.8", &keys).is_err());
    }

    #[test]
    fn stdin_line_for_one_and_many_fields() {
        let one = [key("~studio")];
        assert_eq!(
            parse_line("light 0.8", &one).unwrap(),
            Some((0, "light".into(), serde_json::json!(0.8)))
        );
        assert_eq!(parse_line("   ", &one).unwrap(), None);
        assert!(parse_line("light", &one).is_err());
        // 1 つのときも `<TARGET>` を付けてよい。動かしていない field なら断る
        assert_eq!(
            parse_line("~studio light 0.8", &one).unwrap(),
            Some((0, "light".into(), serde_json::json!(0.8)))
        );
        assert!(parse_line("@waki~studio light 0.8", &one).is_err());
        // 旧い記法（`#`）の `<TARGET>` も、要素の名前と取り違えずに案内して断る
        for old in ["#studio light 0.8", "@mako#live light 0.8"] {
            let refused = format!("{:#}", parse_line(old, &one).unwrap_err());
            assert!(refused.contains("`#` は Room の記号"), "{refused}");
        }
        assert!(parse_initial("#studio light=0.8", &one).is_err());
        // `#` や `~` が途中にあるだけの語は、要素の名前
        assert_eq!(
            parse_line("cue#1 go", &one).unwrap(),
            Some((0, "cue#1".into(), serde_json::json!("go")))
        );
        // アドレスとして読めない頭の語は、要素の名前（前と同じ）
        assert_eq!(
            parse_line("mood calm night", &one).unwrap(),
            Some((0, "mood".into(), serde_json::json!("calm night")))
        );

        let many = [key("~studio"), key("@mako~live")];
        assert_eq!(
            parse_line("~studio light calm", &many).unwrap(),
            Some((0, "light".into(), serde_json::json!("calm")))
        );
        assert!(parse_line("light 0.8", &many).is_err());
        assert!(parse_line("~studio light", &many).is_err());
        let refused = format!("{:#}", parse_line("#studio light 1", &many).unwrap_err());
        assert!(refused.contains("`#` は Room の記号"), "{refused}");
        assert!(parse_line("@waki~studio light 1", &many).is_err());
        assert!(parse_line("studio light 1", &many).is_err());
    }
}
