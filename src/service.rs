//! 常駐（`field up -d` / `field ps` / `field down` / `field remove`）の置き場と、launchd の LaunchAgent。
//!
//! 計算（置き場の導出・試験用ラベルの隔離・plist の組み立て・`launchctl print` の読み取り・
//! `ProgramArguments`）はどの OS でも動き、テストできる。launchd を呼ぶ動作は [`launchd`]（macOS だけ）。
//!
//! 置き場はラベルから決める（既定 `club.chronista.field`）:
//!
//! | 何 | どこ |
//! |---|---|
//! | 退避した実行ファイル | `~/.local/share/club-field/bin/field` |
//! | LaunchAgent | `~/Library/LaunchAgents/club.chronista.field.plist` |
//! | ログ | `~/Library/Logs/club-field.log` |
//!
//! 試すときは `CLUB_FIELD_SERVICE_LABEL`（ラベル）と `CLUB_FIELD_SERVICE_HOME`（`HOME` の代わり）で差し替える。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

use crate::core::FieldKey;

/// 本番のラベル
pub const DEFAULT_LABEL: &str = "club.chronista.field";
/// ラベルを差し替える環境変数（試験用）
pub const LABEL_ENV: &str = "CLUB_FIELD_SERVICE_LABEL";
/// `HOME` の代わりの置き場を差し替える環境変数（試験用）
pub const HOME_ENV: &str = "CLUB_FIELD_SERVICE_HOME";
/// 本番の待ち受けのポート（`[::1]:7879`）。試験用ラベルでは使わせない
pub const PRODUCTION_PORT: u16 = 7879;

/// 置き場の名前の素（`club.chronista.field` → `club-field`）
const SHORT_NAME: &str = "club-field";

/// 常駐の置き場。ラベルと `HOME` 相当から決まる
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServicePaths {
    label: String,
    home: PathBuf,
}

impl ServicePaths {
    /// ラベルを確かめて作る（plist のファイル名と launchd の対象名になるので、使える文字を絞る）
    pub fn new(label: impl Into<String>, home: impl Into<PathBuf>) -> anyhow::Result<Self> {
        let label = label.into();
        check_label(&label)?;
        let home = home.into();
        if !home.is_absolute() {
            bail!("置き場（HOME）は絶対パスで: {}", home.display());
        }
        Ok(Self { label, home })
    }

    /// 環境変数から: ラベルは `CLUB_FIELD_SERVICE_LABEL`（無ければ本番）、
    /// 置き場は `CLUB_FIELD_SERVICE_HOME`（無ければ `HOME`）。決め方は [`resolve`]
    pub fn from_env() -> anyhow::Result<Self> {
        resolve(
            non_empty_env(LABEL_ENV).as_deref(),
            non_empty_env(HOME_ENV).as_deref(),
            non_empty_env("HOME").as_deref(),
        )
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn is_production(&self) -> bool {
        self.label == DEFAULT_LABEL
    }

    /// 置き場の名前: `club.chronista.field` → `club-field`、
    /// `club.chronista.field.test.42` → `club-field.test.42`（ラベルは [`check_label`] で確かめてある）
    pub fn short_name(&self) -> String {
        let rest = self.label.strip_prefix(DEFAULT_LABEL).unwrap_or_default();
        format!("{SHORT_NAME}{rest}")
    }

    /// `~/.local/share/club-field`（`remove` で丸ごと消す）
    pub fn data_dir(&self) -> PathBuf {
        self.home.join(".local/share").join(self.short_name())
    }

    /// 退避した実行ファイル。`target/` はビルドのたびに変わるので、常駐はこのコピーを指す
    pub fn bin_path(&self) -> PathBuf {
        self.data_dir().join("bin/field")
    }

    pub fn plist_path(&self) -> PathBuf {
        self.home
            .join("Library/LaunchAgents")
            .join(format!("{}.plist", self.label))
    }

    pub fn log_path(&self) -> PathBuf {
        self.home
            .join("Library/Logs")
            .join(format!("{}.log", self.short_name()))
    }

    /// launchd の対象（`gui/<uid>/<label>`）
    pub fn service_target(&self, uid: u32) -> String {
        format!("{}/{}", gui_domain(uid), self.label)
    }
}

/// launchd のユーザーのドメイン（`gui/<uid>`）
pub fn gui_domain(uid: u32) -> String {
    format!("gui/{uid}")
}

/// ラベルと置き場を決める。ラベルは `label`（無ければ本番）、置き場は `home_override`（無ければ `real_home`）。
///
/// 本番のラベルで置き場だけを差し替えるのは断る（本当の `HOME` と同じなら差し替えていないのと同じ）。
/// launchd の job（`gui/<uid>/<label>`）は置き場によらないので、置き場だけ分けても本物の常駐を止めてしまう
pub fn resolve(
    label: Option<&str>,
    home_override: Option<&str>,
    real_home: Option<&str>,
) -> anyhow::Result<ServicePaths> {
    let label = label.unwrap_or(DEFAULT_LABEL);
    let home = home_override
        .or(real_home)
        .with_context(|| format!("HOME も {HOME_ENV} も無い"))?;
    if label == DEFAULT_LABEL
        && let Some(home) = home_override
        && real_home.is_none_or(|real| Path::new(real) != Path::new(home))
    {
        bail!(
            "{HOME_ENV} を差し替えるなら {LABEL_ENV} も（例: {DEFAULT_LABEL}.test.1）。\
             本番のラベルのままだと本物の常駐（{DEFAULT_LABEL}）に触れる"
        );
    }
    ServicePaths::new(label, home)
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// ラベルは本番（`club.chronista.field`）か、その下（`club.chronista.field.<suffix>`）だけ。
/// suffix は `[A-Za-z0-9._-]` で、空・`.` で終わる・`..` を含むものは断る
/// （ファイル名に使い、`remove` が消す。ほかのアプリの job・plist・置き場に触れないため）
fn check_label(label: &str) -> anyhow::Result<()> {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    let suffix_ok = |suffix: &str| {
        !suffix.is_empty()
            && !suffix.ends_with('.')
            && !suffix.contains("..")
            && suffix.chars().all(allowed)
    };
    let ok = label == DEFAULT_LABEL
        || label
            .strip_prefix(DEFAULT_LABEL)
            .and_then(|rest| rest.strip_prefix('.'))
            .is_some_and(suffix_ok);
    if !ok {
        bail!(
            "ラベル {label:?} は使えない（{DEFAULT_LABEL} か {DEFAULT_LABEL}.<[A-Za-z0-9._-]>。例: {DEFAULT_LABEL}.test.1）"
        );
    }
    Ok(())
}

/// 試験用ラベル（本番以外）が本番に触れる組み合わせ。空なら `up -d` してよい。
///
/// - 本番のポート（7879）で待ち受けると、本番の field とぶつかる
/// - 置き場が本当の `HOME` だと、本番の LaunchAgents / Logs に試験の物が混ざる
pub fn isolation_problems(
    paths: &ServicePaths,
    real_home: Option<&Path>,
    listen: SocketAddr,
) -> Vec<String> {
    if paths.is_production() {
        return Vec::new();
    }
    let mut found = Vec::new();
    if listen.port() == PRODUCTION_PORT {
        found.push(format!(
            "ポート {PRODUCTION_PORT} は本番の待ち受け。試験用ラベル {} では別のポートに（--listen）",
            paths.label()
        ));
    }
    if real_home.is_some_and(|home| home == paths.home()) {
        found.push(format!(
            "置き場が本当の HOME（{}）。試験用ラベル {} では {HOME_ENV} で分ける",
            paths.home().display(),
            paths.label()
        ));
    }
    found
}

/// 待ち受け先に、同じマシンからつなぐときのアドレス（`0.0.0.0` / `[::]` は、同じ種類の loopback に読み替える）
pub fn connect_addr(listen: SocketAddr) -> SocketAddr {
    let ip = match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    SocketAddr::new(ip, listen.port())
}

/// launchd に渡す起動の引数: 退避した実行ファイルを、フォアグラウンドの `field up` で起こす（`-d` は付けない）。
/// `jwks` は絶対パスで渡す（常駐の作業ディレクトリは、`up -d` を打った場所と違う）
pub fn program_arguments(
    bin: &Path,
    listen: SocketAddr,
    jwks: Option<&str>,
    place: &str,
    keys: &[FieldKey],
    initial: &[String],
) -> Vec<String> {
    let mut args = vec![
        bin.display().to_string(),
        "up".to_string(),
        "--listen".to_string(),
        listen.to_string(),
        "--place".to_string(),
        place.to_string(),
    ];
    if let Some(jwks) = jwks {
        args.push("--jwks".to_string());
        args.push(jwks.to_string());
    }
    for key in keys {
        args.push("--field".to_string());
        args.push(key.canonical());
    }
    for pair in initial {
        args.push("--set".to_string());
        args.push(pair.clone());
    }
    args
}

/// LaunchAgent の中身（XML1 の plist）。
/// `KeepAlive` は `SuccessfulExit = false`: SIGTERM で正常に（exit 0）終われば起こし直さず、
/// 異常に終わったときだけ起こし直す
pub fn plist_xml(paths: &ServicePaths, program_arguments: &[String]) -> String {
    let args = program_arguments
        .iter()
        .map(|arg| format!("    <string>{}</string>\n", xml_escape(arg)))
        .collect::<String>();
    let working_directory = paths
        .bin_path()
        .parent()
        .map(|dir| dir.display().to_string())
        .unwrap_or_default();
    let log = xml_escape(&paths.log_path().display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{args}  </array>
  <key>WorkingDirectory</key>
  <string>{working_directory}</string>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#,
        label = xml_escape(paths.label()),
        working_directory = xml_escape(&working_directory),
    )
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// `launchctl print gui/<uid>/<label>` の要るところだけ
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobState {
    /// `running` / `not running` など
    pub state: Option<String>,
    pub pid: Option<u32>,
    /// 前の終わり方（`last terminating signal` か `last exit code`）
    pub last_exit: Option<String>,
}

impl JobState {
    pub fn is_running(&self) -> bool {
        self.state.as_deref() == Some("running") && self.pid.is_some()
    }
}

/// `launchctl print` の出力を読む。見るのは一段目（タブ 1 つ）の行だけ
/// （`endpoints` などの入れ子にも `state` がある）
pub fn parse_launchctl_print(out: &str) -> JobState {
    let mut job = JobState::default();
    let mut exit_code = None;
    let mut signal = None;
    for line in out.lines() {
        let Some(line) = line.strip_prefix('\t') else {
            continue;
        };
        if line.starts_with('\t') {
            continue;
        }
        let Some((key, value)) = line.split_once(" = ") else {
            continue;
        };
        let value = value.trim();
        match key {
            "state" => job.state = Some(value.to_string()),
            "pid" => job.pid = value.parse().ok(),
            "last exit code" => exit_code = Some(value.to_string()),
            "last terminating signal" => signal = Some(value.to_string()),
            _ => {}
        }
    }
    job.last_exit = signal.or(exit_code);
    job
}

/// 実行ファイルを `dest` へ退避する。走っている実行ファイルを上書きしないよう、
/// 同じディレクトリの一時ファイル（`field.new.<pid>`）に写して 0o755 にしてから、rename で差し替える
/// （macOS では上書きするとコード署名の vnode キャッシュが壊れ、次の起動が SIGKILL される）。
///
/// `source` と `dest` が同じファイルなら写さない。写したら `true`
pub fn install_binary(source: &Path, dest: &Path) -> anyhow::Result<bool> {
    let source = source
        .canonicalize()
        .with_context(|| format!("実行ファイルが見つからない: {}", source.display()))?;
    if dest.canonicalize().is_ok_and(|dest| dest == source) {
        return Ok(false);
    }
    let dir = dest
        .parent()
        .with_context(|| format!("置き場が無い: {}", dest.display()))?;
    std::fs::create_dir_all(dir).with_context(|| format!("{} を作れない", dir.display()))?;
    let file_name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("field");
    let staging = dir.join(format!("{file_name}.new.{}", std::process::id()));
    let copied = (|| -> anyhow::Result<()> {
        std::fs::copy(&source, &staging)
            .with_context(|| format!("{} を写せない", source.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755))
                .with_context(|| format!("{} を実行できるようにできない", staging.display()))?;
        }
        std::fs::rename(&staging, dest)
            .with_context(|| format!("{} に差し替えられない", dest.display()))
    })();
    if copied.is_err() {
        let _ = std::fs::remove_file(&staging);
    }
    copied.map(|()| true)
}

/// ログの最後の `lines` 行（無ければその旨）
pub fn log_tail(log: &Path, lines: usize) -> String {
    match std::fs::read_to_string(log) {
        Ok(text) => {
            let all = text.lines().collect::<Vec<_>>();
            all[all.len().saturating_sub(lines)..].join("\n")
        }
        Err(_) => format!("（ログはまだ無い: {}）", log.display()),
    }
}

/// launchd を呼ぶ動作（macOS だけ）
#[cfg(target_os = "macos")]
pub mod launchd {
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use anyhow::{Context, bail};

    use super::{JobState, ServicePaths, gui_domain, parse_launchctl_print, plist_xml};

    /// 降りる・立ち上がるのを待つ長さ
    pub const PATIENCE: Duration = Duration::from_secs(10);

    /// 自分の uid（`id -u`）
    pub fn uid() -> anyhow::Result<u32> {
        let out = Command::new("id")
            .arg("-u")
            .output()
            .context("id -u を呼べない")?;
        if !out.status.success() {
            bail!("id -u が失敗した");
        }
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .context("id -u の出力が読めない")
    }

    /// launchd に載っていれば、その様子。載っていなければ `None`
    pub fn print(paths: &ServicePaths, uid: u32) -> Option<JobState> {
        let out = Command::new("launchctl")
            .arg("print")
            .arg(paths.service_target(uid))
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| parse_launchctl_print(&String::from_utf8_lossy(&out.stdout)))
    }

    /// 載っていれば降ろし（SIGTERM で graceful に止まる）、消えるまで待つ。降ろしたら、そのときの pid
    pub fn bootout(paths: &ServicePaths, uid: u32) -> anyhow::Result<Option<Option<u32>>> {
        let Some(job) = print(paths, uid) else {
            return Ok(None);
        };
        // 結果は見ない（降りたかどうかは print で確かめる）
        let _ = Command::new("launchctl")
            .arg("bootout")
            .arg(paths.service_target(uid))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let deadline = Instant::now() + PATIENCE;
        while print(paths, uid).is_some() {
            if Instant::now() > deadline {
                bail!(
                    "launchd から降ろせない（{}）。`launchctl print {}` で様子を見る",
                    paths.label(),
                    paths.service_target(uid)
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if let Some(pid) = job.pid {
            wait_exited(pid)?;
        }
        Ok(Some(job.pid))
    }

    /// pid が居なくなるまで待つ（`kill -0`）
    pub fn wait_exited(pid: u32) -> anyhow::Result<()> {
        let deadline = Instant::now() + PATIENCE;
        while is_alive(pid) {
            if Instant::now() > deadline {
                bail!("pid {pid} が止まらない");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    /// `pid` が UDP（QUIC）の `port` を持っているか（`lsof`）
    pub fn holds_udp_port(pid: u32, port: u16) -> bool {
        Command::new("/usr/sbin/lsof")
            .args(["-nP", "-a", "-p", &pid.to_string()])
            .arg(format!("-iUDP:{port}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    pub fn is_alive(pid: u32) -> bool {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    /// plist を一時ファイルに書き、`plutil -lint` を通してから rename で置く
    /// （壊れた plist を置くと、次のログインで止まり続ける）
    pub fn write_plist(paths: &ServicePaths, program_arguments: &[String]) -> anyhow::Result<()> {
        let plist = paths.plist_path();
        let dir = plist.parent().context("LaunchAgents の置き場が無い")?;
        std::fs::create_dir_all(dir).with_context(|| format!("{} を作れない", dir.display()))?;
        let staging = dir.join(format!(
            "{}.plist.new.{}",
            paths.label(),
            std::process::id()
        ));
        let written = (|| -> anyhow::Result<()> {
            std::fs::write(&staging, plist_xml(paths, program_arguments))
                .with_context(|| format!("{} に書けない", staging.display()))?;
            let lint = Command::new("plutil")
                .args(["-lint", "-s"])
                .arg(&staging)
                .status()
                .context("plutil を呼べない")?;
            if !lint.success() {
                bail!("plist を組めない（plutil -lint が通らない）");
            }
            std::fs::rename(&staging, &plist)
                .with_context(|| format!("{} に置けない", plist.display()))
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&staging);
        }
        written
    }

    /// `launchctl bootstrap gui/<uid> <plist>`
    pub fn bootstrap(paths: &ServicePaths, uid: u32) -> anyhow::Result<()> {
        let out = Command::new("launchctl")
            .arg("bootstrap")
            .arg(gui_domain(uid))
            .arg(paths.plist_path())
            .output()
            .context("launchctl を呼べない")?;
        if !out.status.success() {
            bail!(
                "launchctl bootstrap が失敗した: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    /// 消す（無ければ何もしない）。消したら `true`
    pub fn remove_file(path: &Path) -> anyhow::Result<bool> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).with_context(|| format!("{} を消せない", path.display())),
        }
    }

    /// ディレクトリを丸ごと消す（無ければ何もしない）。消したら `true`
    pub fn remove_dir(path: &Path) -> anyhow::Result<bool> {
        match std::fs::remove_dir_all(path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).with_context(|| format!("{} を消せない", path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(label: &str) -> ServicePaths {
        ServicePaths::new(label, "/Users/mako").unwrap()
    }

    fn addr(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn production_paths_follow_the_label() {
        let p = paths(DEFAULT_LABEL);
        assert!(p.is_production());
        assert_eq!(p.short_name(), "club-field");
        assert_eq!(
            p.bin_path(),
            Path::new("/Users/mako/.local/share/club-field/bin/field")
        );
        assert_eq!(
            p.data_dir(),
            Path::new("/Users/mako/.local/share/club-field")
        );
        assert_eq!(
            p.plist_path(),
            Path::new("/Users/mako/Library/LaunchAgents/club.chronista.field.plist")
        );
        assert_eq!(
            p.log_path(),
            Path::new("/Users/mako/Library/Logs/club-field.log")
        );
        assert_eq!(p.service_target(501), "gui/501/club.chronista.field");
    }

    #[test]
    fn test_labels_get_their_own_places() {
        let p = paths("club.chronista.field.test.42");
        assert!(!p.is_production());
        assert_eq!(p.short_name(), "club-field.test.42");
        assert_eq!(
            p.bin_path(),
            Path::new("/Users/mako/.local/share/club-field.test.42/bin/field")
        );
        assert_eq!(
            p.log_path(),
            Path::new("/Users/mako/Library/Logs/club-field.test.42.log")
        );
    }

    #[test]
    fn labels_outside_the_field_namespace_are_refused() {
        // ほかのアプリの job・plist・置き場を止めたり消したりしない
        for label in [
            "dev.example",
            "com.foo.agent",
            "club.chronista.fieldx",
            "club.chronista.field.",
        ] {
            assert!(ServicePaths::new(label, "/tmp").is_err(), "{label:?}");
        }
    }

    #[test]
    fn production_label_refuses_a_substituted_home() {
        // 置き場だけを差し替えても、launchd の job（gui/<uid>/club.chronista.field）は本物のまま
        assert!(resolve(None, Some("/tmp/x"), Some("/Users/mako")).is_err());
        assert!(resolve(Some(DEFAULT_LABEL), Some("/tmp/x"), Some("/Users/mako")).is_err());
        // 本当の HOME と同じなら、差し替えていないのと同じ
        assert!(
            resolve(None, Some("/Users/mako"), Some("/Users/mako"))
                .unwrap()
                .is_production()
        );
        let p = resolve(None, None, Some("/Users/mako")).unwrap();
        assert_eq!(p.home(), Path::new("/Users/mako"));
        let p = resolve(
            Some("club.chronista.field.test.1"),
            Some("/tmp/x"),
            Some("/Users/mako"),
        )
        .unwrap();
        assert_eq!(p.home(), Path::new("/tmp/x"));
        assert!(resolve(None, None, None).is_err());
    }

    #[test]
    fn unsafe_labels_and_relative_homes_are_refused() {
        assert!(ServicePaths::new("", "/tmp").is_err());
        for suffix in ["a/b", "a..b", "..", "a.", "a b", "ラベル", "a<b"] {
            let label = format!("{DEFAULT_LABEL}.{suffix}");
            assert!(ServicePaths::new(&label, "/tmp").is_err(), "{label:?}");
        }
        assert!(ServicePaths::new(format!("{DEFAULT_LABEL}.test_1-a.b"), "/tmp").is_ok());
        assert!(ServicePaths::new(DEFAULT_LABEL, "relative/home").is_err());
    }

    #[test]
    fn production_label_is_never_isolation_checked() {
        let p = paths(DEFAULT_LABEL);
        assert!(
            isolation_problems(&p, Some(Path::new("/Users/mako")), addr("[::1]:7879")).is_empty()
        );
    }

    #[test]
    fn test_label_must_not_touch_production_port_or_home() {
        let p = paths("club.chronista.field.test.1");
        let real = Some(Path::new("/Users/mako"));
        assert_eq!(isolation_problems(&p, real, addr("[::1]:7879")).len(), 2);
        assert_eq!(isolation_problems(&p, real, addr("[::1]:17879")).len(), 1);
        let isolated = ServicePaths::new("club.chronista.field.test.1", "/tmp/field-test").unwrap();
        assert!(isolation_problems(&isolated, real, addr("[::1]:17879")).is_empty());
        assert_eq!(
            isolation_problems(&isolated, real, addr("127.0.0.1:7879")).len(),
            1
        );
        assert!(isolation_problems(&isolated, None, addr("[::1]:17879")).is_empty());
    }

    #[test]
    fn program_arguments_run_the_retired_binary_in_the_foreground() {
        let keys = [
            FieldKey::parse("~studio").unwrap(),
            FieldKey::parse("@mako~live").unwrap(),
        ];
        let args = program_arguments(
            Path::new("/Users/mako/.local/share/club-field/bin/field"),
            addr("[::1]:7879"),
            None,
            "local",
            &keys,
            &["~studio light=0.8".to_string()],
        );
        assert_eq!(
            args,
            [
                "/Users/mako/.local/share/club-field/bin/field",
                "up",
                "--listen",
                "[::1]:7879",
                "--place",
                "local",
                "--field",
                "~studio",
                "--field",
                "@mako~live",
                "--set",
                "~studio light=0.8",
            ]
        );
        assert!(!args.iter().any(|arg| arg == "-d" || arg == "--detach"));
    }

    #[test]
    fn program_arguments_carry_the_jwks() {
        let args = program_arguments(
            Path::new("/bin/field"),
            addr("0.0.0.0:7879"),
            Some("/etc/hub jwks.json"),
            "cloud",
            &[FieldKey::parse("@mako~live").unwrap()],
            &[],
        );
        assert_eq!(
            args,
            [
                "/bin/field",
                "up",
                "--listen",
                "0.0.0.0:7879",
                "--place",
                "cloud",
                "--jwks",
                "/etc/hub jwks.json",
                "--field",
                "@mako~live",
            ]
        );
    }

    #[test]
    fn wildcard_listen_is_reached_through_loopback() {
        for (listen, connect) in [
            ("0.0.0.0:7879", "127.0.0.1:7879"),
            ("[::]:7879", "[::1]:7879"),
            ("[::1]:7879", "[::1]:7879"),
            ("127.0.0.1:1", "127.0.0.1:1"),
            ("192.168.1.5:7879", "192.168.1.5:7879"),
        ] {
            assert_eq!(connect_addr(addr(listen)), addr(connect));
        }
    }

    #[test]
    fn plist_restarts_only_on_failure_and_escapes_text() {
        let p = paths(DEFAULT_LABEL);
        let args = vec![
            "/bin/field".to_string(),
            "--set".to_string(),
            "x=<a&b>".to_string(),
        ];
        let xml = plist_xml(&p, &args);
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist"));
        assert!(xml.contains("<key>Label</key>\n  <string>club.chronista.field</string>"));
        assert!(xml.contains("    <string>/bin/field</string>\n    <string>--set</string>\n"));
        assert!(xml.contains("<string>x=&lt;a&amp;b&gt;</string>"));
        assert!(xml.contains("<key>RunAtLoad</key>\n  <true/>"));
        assert!(xml.contains(
            "<key>KeepAlive</key>\n  <dict>\n    <key>SuccessfulExit</key>\n    <false/>\n  </dict>"
        ));
        assert!(xml.contains(
            "<key>WorkingDirectory</key>\n  <string>/Users/mako/.local/share/club-field/bin</string>"
        ));
        assert_eq!(
            xml.matches("<string>/Users/mako/Library/Logs/club-field.log</string>")
                .count(),
            2
        );
    }

    #[test]
    fn launchctl_print_reads_only_the_top_level() {
        let out = "gui/501/club.chronista.field = {\n\
                   \tactive count = 1\n\
                   \tpath = /Users/mako/Library/LaunchAgents/club.chronista.field.plist\n\
                   \tstate = running\n\
                   \tprogram = /Users/mako/.local/share/club-field/bin/field\n\
                   \tendpoints = {\n\
                   \t\tstate = waiting\n\
                   \t\tpid = 1\n\
                   \t}\n\
                   \truns = 3\n\
                   \tpid = 4242\n\
                   \tlast exit code = 0\n\
                   }\n";
        let job = parse_launchctl_print(out);
        assert_eq!(job.state.as_deref(), Some("running"));
        assert_eq!(job.pid, Some(4242));
        assert_eq!(job.last_exit.as_deref(), Some("0"));
        assert!(job.is_running());

        let stopped = parse_launchctl_print(
            "x = {\n\tstate = not running\n\tlast exit code = 1\n\tlast terminating signal = Killed: 9\n}\n",
        );
        assert_eq!(stopped.state.as_deref(), Some("not running"));
        assert_eq!(stopped.pid, None);
        assert_eq!(stopped.last_exit.as_deref(), Some("Killed: 9"));
        assert!(!stopped.is_running());
        assert_eq!(parse_launchctl_print(""), JobState::default());
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("club-field-service-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn install_binary_renames_a_fresh_copy_into_place() {
        let dir = scratch("install");
        let source = dir.join("source");
        std::fs::write(&source, b"v1").unwrap();
        let dest = dir.join("share/bin/field");

        assert!(install_binary(&source, &dest).unwrap());
        assert_eq!(std::fs::read(&dest).unwrap(), b"v1");
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            assert_eq!(
                std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
                0o755
            );
            // 上書きではなく差し替え（inode が変わる）
            let before = std::fs::metadata(&dest).unwrap().ino();
            std::fs::write(&source, b"v2").unwrap();
            assert!(install_binary(&source, &dest).unwrap());
            assert_ne!(std::fs::metadata(&dest).unwrap().ino(), before);
            assert_eq!(std::fs::read(&dest).unwrap(), b"v2");
        }
        // 一時ファイルは残らない
        let left = std::fs::read_dir(dest.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(left, ["field"]);
        // 同じファイルなら写さない
        assert!(!install_binary(&dest, &dest).unwrap());
        // 元が無ければ断る
        assert!(install_binary(&dir.join("missing"), &dest).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn log_tail_takes_the_last_lines() {
        let dir = scratch("tail");
        let log = dir.join("field.log");
        assert!(log_tail(&log, 3).contains("ログはまだ無い"));
        std::fs::write(&log, "1\n2\n3\n4\n5\n").unwrap();
        assert_eq!(log_tail(&log, 2), "4\n5");
        assert_eq!(log_tail(&log, 10), "1\n2\n3\n4\n5");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
