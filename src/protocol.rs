//! 入口。KDL のスキーマ（`schemas/field.kdl`）と、unison の channel。
//!
//! 入った人 1 人につき、道が 2 本:
//! - `presence`（入る人が開く）: `Join` で入り、`Set` で置き換えを頼む。
//!   `List` で、この入口が置いている field の一覧を聞ける（入る前でも後でも。入ることは変えない）。
//!   channel が閉じたら出ていく（操作としての「出ていく」は無い）
//! - `feed`（field が開く）: 要素の変動を `Update` として書き続ける
//!
//! 運び方（control は入る人が開き、feed は配り手が開く 2 本の道）は、club-unison の
//! `unison::sync` のものをそのまま使う。`Set` の中身と応答、`Update`、feed へ書き続ける係
//! （[`spawn_feed`]）は `unison::sync` の部品。field が持つのは、`Join` に名札（持ち主 + 名前）を
//! 載せて [`Host`] から入る先を引くことと、応答に名札の付いた状態（[`FieldSnapshot`]）を返すことだけ。
//!
//! feed を field の側から開くのは、受け取る側が stream を直接読むため。
//! 入る人が開く channel の event は、受け取る側の待ち行列（256 件）が満ちると黙って捨てられる
//! （club-unison の `UnisonChannel`）。field の側から開いた stream にはその待ち行列が無く、
//! 受け取りが遅ければ QUIC の流量制御で送る側が待たされる。待たされている間の変動は、
//! 購読（sync）が要素ごとに最新の値へ畳む。
//!
//! field が止まったら、こちらから feed と presence を閉じる。
//!
//! 待ち受けるのは、[`Host`] に置いてあるもの（field そのもの、または中継）。
//! 中継（[`RelayHandle`](crate::relay::RelayHandle)）に入る人にも、同じ道で同じ受け答えをする。
//!
//! 入ってよいか（`join_token`）と役は [`AuthPolicy`] が `Join` で決め、`Set` のたびに役が要素を許すかを見る。
//! 中継は上流へ自分の資格で入っているので、上流からは下流の役が見えない。だから中継の入口でも必ず見る
//! （モデル `docs/model/auth.qnt` の `naiveRelay` が、見ないと破れることを示す）。
//! `List` は入る前の案内なので、認可のある入口でも誰にでも答える（要素の中身は含まない）。
//!
//! presence は 1 本ごとに別のタスクで応対する。中継が、ある人の頼みで上流の返事を待っていても、
//! ほかの人の `Join` / `Set` は待たされない。1 本の presence の中では、頼みを届いた順に 1 つずつ運ぶ
//! （1 人の頼みの順番を保つ）。

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use unison::ProtocolServer;
use unison::network::context::ConnectionContext;
use unison::network::server::ServerHandle;
use unison::network::{MessageType, NetworkError, ProtocolMessage, UnisonChannel};

use crate::auth::{AuthPolicy, Role};
use crate::core::{FieldError, FieldKey, FieldSnapshot, VisitorId};
use crate::host::{Host, Hosted};
use crate::relay::{RelayAudience, RelayHandle, RelayPresence};
use crate::runtime::{FieldHandle, Presence};
use crate::sync::{
    FeedSource, SlotUpdate, SyncError, into_set_reply, parse_set_request, spawn_feed,
};

/// `Join` / `Set` / `Update` の名前と、`Set` の中身・応答は `unison::sync` と同じもの
pub use crate::sync::{JOIN, SET, SetReply, SetRequest, UPDATE};

/// スキーマの正本はファイル。ビルドに焼き込み、discovery で配る
pub const FIELD_KDL: &str = include_str!("../schemas/field.kdl");

pub const PROTOCOL_NAME: &str = "field";
pub const NAMESPACE: &str = "club.chronista.field";
pub const PRESENCE: &str = "presence";
pub const FEED: &str = "feed";

/// この入口が置いている field（と中継）の一覧を頼む。入っていてもいなくても答え、
/// 入っていること（`Join`）は変えない。Join の前に、入る先の名前を知るために使う
pub const LIST: &str = "List";

/// `List` の応答: `{"fields": [{"owner": "", "name": "hq"}, …]}`（持ち主 → 名前の順）
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListReply {
    pub fields: Vec<FieldKey>,
}

/// `Join` の中身
#[derive(Clone, Serialize, Deserialize)]
pub struct JoinRequest {
    pub owner: String,
    pub name: String,
    /// Hub が署名した入場券。無ければ JSON にも現れない
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_token: Option<String>,
}

/// 入場券の中身は出さない（ログに残ると、期限まで使い回せる）
impl std::fmt::Debug for JoinRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinRequest")
            .field("owner", &self.owner)
            .field("name", &self.name)
            .field("join_token", &self.join_token.as_ref().map(|_| "…"))
            .finish()
    }
}

/// `Join` の応答。入れたら状態、入れなかったら理由
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JoinReply {
    Joined(FieldSnapshot),
    Refused { error: String },
}

/// 動いているサーバ
pub struct FieldServer {
    handle: ServerHandle,
}

impl FieldServer {
    /// 認可なしで待ち受けを始める（手元の開発用。入った人は全員が演者）
    pub async fn start(host: Arc<Host>, listen: &str) -> anyhow::Result<Self> {
        Self::start_with_auth(host, listen, AuthPolicy::OpenLocal).await
    }

    /// 入場の決まりを付けて、待ち受けを始める
    pub async fn start_with_auth(
        host: Arc<Host>,
        listen: &str,
        auth: AuthPolicy,
    ) -> anyhow::Result<Self> {
        let server =
            ProtocolServer::with_identity(PROTOCOL_NAME, env!("CARGO_PKG_VERSION"), NAMESPACE);
        server.enable_discovery(FIELD_KDL).await?;
        server
            .register_channel(PRESENCE, move |ctx, stream| {
                let (host, auth) = (host.clone(), auth.clone());
                async move {
                    serve_presence(host, auth, ctx, Arc::new(UnisonChannel::new(stream))).await
                }
            })
            .await;
        let handle = Arc::new(server).listener(listen).spawn().await?;
        Ok(Self { handle })
    }

    /// 実際に待ち受けているアドレス
    pub fn local_addr(&self) -> SocketAddr {
        self.handle.local_addr()
    }

    /// 待ち受けをやめる
    pub async fn shutdown(self) {
        if let Err(error) = self.handle.shutdown().await {
            tracing::warn!("待ち受けの終了で問題: {error}");
        }
    }
}

/// 入っている間の持ち物
struct Joined {
    /// 置き換えの頼みの行き先
    door: Door,
    /// 入るときに確かめた役（何を置き換えられるか）
    role: Role,
    /// 変動を feed へ書く係。これを止める = 入っていることを手放す = 出ていく
    forwarder: tokio::task::JoinHandle<()>,
}

/// 置き換えの頼みの行き先。観客の頼みは、割り当て（[`crate::quota`]）を見る口を通す
enum Door {
    Field(FieldHandle),
    FieldAudience(FieldHandle, VisitorId),
    Relay(RelayHandle),
    RelayAudience(RelayHandle, RelayAudience),
}

/// 入っている、ということ。手放す（drop する）と出ていく
enum Visit {
    Field(Presence),
    Relay(RelayPresence),
}

impl FeedSource for Visit {
    async fn next(&mut self) -> Option<Vec<SlotUpdate>> {
        match self {
            Visit::Field(presence) => presence.next().await,
            Visit::Relay(presence) => presence.next().await,
        }
    }
}

/// 入っていない相手が起こせる警告を書いてよいか: プロセス全体で 1 秒に 1 行まで（超えたぶんは捨てる）。
/// 外から届く入口で、断られ続けるだけでログ（ディスク）を埋められないように
fn may_log_stranger() -> bool {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let ok = last.is_none_or(|at| at.elapsed() >= Duration::from_secs(1));
    if ok {
        *last = Some(Instant::now());
    }
    ok
}

/// presence 1 本ぶんの応対
async fn serve_presence(
    host: Arc<Host>,
    auth: AuthPolicy,
    ctx: Arc<ConnectionContext>,
    channel: Arc<UnisonChannel>,
) -> Result<(), NetworkError> {
    let mut joined: Option<Joined> = None;

    let result = loop {
        let message = match channel.recv().await {
            Ok(message) if message.msg_type == MessageType::Request => message,
            Ok(_) => continue,
            Err(error) if error.is_normal_close() => break Ok(()),
            Err(error) => break Err(error),
        };
        let sent = match message.method.as_str() {
            JOIN => {
                let reply = if joined.is_some() {
                    JoinReply::Refused {
                        error: "already_joined".into(),
                    }
                } else {
                    match join(&host, &auth, &ctx, &channel, &message).await {
                        Ok((snapshot, entered)) => {
                            joined = Some(entered);
                            JoinReply::Joined(snapshot)
                        }
                        Err(reason) => JoinReply::Refused {
                            error: reason.into(),
                        },
                    }
                };
                channel
                    .send_response(message.id, &message.method, &reply)
                    .await
            }
            SET => {
                let reply = match &joined {
                    Some(joined) => set(joined, &message).await,
                    None => SetReply::Refused {
                        error: "not_joined".into(),
                    },
                };
                channel
                    .send_response(message.id, &message.method, &reply)
                    .await
            }
            // 入っているかどうかに関わらず答える（joined には触れない）
            LIST => {
                let reply = ListReply {
                    fields: host.all_fields(),
                };
                channel
                    .send_response(message.id, &message.method, &reply)
                    .await
            }
            other => {
                if may_log_stranger() {
                    let name: String = other.chars().take(64).collect();
                    tracing::warn!("知らない request: {name:?}");
                }
                channel
                    .send_error(
                        message.id,
                        &message.method,
                        &serde_json::json!({ "error": "unknown_request" }),
                    )
                    .await
            }
        };
        if let Err(error) = sent {
            break Err(error);
        }
    };

    if let Some(joined) = joined.take() {
        joined.forwarder.abort();
    }
    result
}

/// 入る: field（または中継）に入り、feed を開き、変動を書く係を立てる
async fn join(
    host: &Host,
    auth: &AuthPolicy,
    ctx: &ConnectionContext,
    channel: &Arc<UnisonChannel>,
    message: &ProtocolMessage,
) -> Result<(FieldSnapshot, Joined), &'static str> {
    let request: JoinRequest = message
        .payload_as_value()
        .ok()
        .and_then(|value| serde_json::from_value(value).ok())
        .ok_or("bad_request")?;
    let key = FieldKey::new(request.owner, request.name);
    // 入る先を引く前に確かめる。理由はこちらのログにだけ残す
    let role = auth
        .admit(&key, request.join_token.as_deref())
        .map_err(|reason| {
            // 名乗られた key は確かめる前の値なので、置いてある field のものだけを出す
            if may_log_stranger() {
                match host.find(&key) {
                    Some(_) => tracing::warn!("入場を断った（{key}）: {reason}"),
                    None => tracing::warn!("入場を断った（置いていない field）: {reason}"),
                }
            }
            "unauthorized"
        })?;
    let (snapshot, visit, door) = match (host.find(&key).ok_or("no_such_field")?, &role) {
        (Hosted::Field(field), Role::Performer) => {
            let (snapshot, presence) = field.join().await.map_err(|_| "stopped")?;
            (snapshot, Visit::Field(presence), Door::Field(field))
        }
        (Hosted::Field(field), Role::Audience { sub }) => {
            let joined = field.join_as_audience(sub).await;
            let (snapshot, presence) = joined.map_err(|_| "stopped")?;
            let door = Door::FieldAudience(field, presence.visitor());
            (snapshot, Visit::Field(presence), door)
        }
        (Hosted::Relay(relay), role) => {
            let (snapshot, presence) = relay.join().map_err(|_| "stopped")?;
            let door = match role {
                Role::Performer => Door::Relay(relay),
                Role::Audience { sub } => {
                    let audience = relay.enter_audience(sub);
                    Door::RelayAudience(relay, audience)
                }
            };
            (snapshot, Visit::Relay(presence), door)
        }
    };
    // 応答より先に feed を開く。開けなければ入れない（visit はここで手放され、出ていく）
    let feed = ctx.open_server_stream(FEED).await.map_err(|error| {
        tracing::warn!("field {key}: feed を開けない: {error}");
        "feed_unavailable"
    })?;
    // 書く係も応答より先に立つので、Update が応答より先に届くことがある。
    // 入った時点の状態は応答で、それより後の変動は feed で届く。
    // 道が違うので届く順番は決まらないが、受け取る側は rev で合流させる。
    // field（中継なら、中継か上流）が止まったとき、または feed に書けなくなったときは、
    // 書く係が presence も閉じて終わる（feed を失ったまま入っている人は残らない）
    let forwarder = spawn_feed(visit, feed, channel.clone());
    Ok((
        snapshot,
        Joined {
            door,
            role,
            forwarder,
        },
    ))
}

/// 置き換えを頼まれた: field で確定し（中継なら上流へ運び）、確定した変動を返す。
/// 空の要素名と、役が許さない要素は、field に渡す前に（中継なら上流へ運ぶ前に）断る。
/// 頼まれた値（[`SetRequest`] の `payload`）は、JSON に戻さず、バイト列のまま渡す
async fn set(joined: &Joined, message: &ProtocolMessage) -> SetReply {
    let request = match parse_set_request(message) {
        Ok(request) => request,
        Err(reason) => {
            return SetReply::Refused {
                error: reason.into(),
            };
        }
    };
    if !joined.role.can_set(&request.slot) {
        return SetReply::Refused {
            error: "forbidden".into(),
        };
    }
    let (slot, payload) = (request.slot, request.payload);
    // 中継では、上流が断った理由をそのまま返す
    let (confirmed, relay) = match &joined.door {
        Door::Field(field) => {
            let confirmed = field.set_bytes(slot, payload).await;
            (confirmed.map_err(field_refusal), None)
        }
        Door::FieldAudience(field, visitor) => {
            let confirmed = field.set_as_audience(*visitor, slot, payload).await;
            (confirmed.map_err(field_refusal), None)
        }
        Door::Relay(relay) => (relay.set_bytes(slot, payload).await, Some(relay)),
        Door::RelayAudience(relay, audience) => {
            (audience.set_bytes(&slot, &payload).await, Some(relay))
        }
    };
    match (confirmed, relay) {
        // 上流に届いたか（確定したか）は分からない。確定していれば feed で届く。
        // どの中継の頼みかをログに残すため、ここで応答にする（into_set_reply の警告には鍵が無い）
        (Err(SyncError::Unreachable(detail)), Some(relay)) => {
            tracing::warn!("中継 {}: 上流に届かない: {detail}", relay.key());
            SetReply::Refused {
                error: "unreachable".into(),
            }
        }
        (confirmed, _) => into_set_reply(confirmed),
    }
}

/// field の断りを、同期の層の断りに読み替える（置き換えの頼みに返るのは、止まっている・
/// もう出ていった・要素の名前が空・観客の割り当てに合わない、のどれか）
fn field_refusal(error: FieldError) -> SyncError {
    match error {
        FieldError::EmptySlotName => SyncError::Refused("bad_request".into()),
        FieldError::AudienceRefused(reason) => SyncError::Refused(reason.into()),
        FieldError::NotJoined => SyncError::Refused("not_joined".into()),
        _ => SyncError::Closed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// スキーマ（`schemas/field.kdl`）の request / event の名前は、運び方（`unison::sync`）が
    /// 使う名前と同じでなければならない
    #[test]
    fn schema_names_match_unison_sync() {
        for declared in [
            format!("channel \"{PRESENCE}\" from=\"client\""),
            format!("channel \"{FEED}\" from=\"server\""),
            format!("request \"{JOIN}\""),
            format!("request \"{SET}\""),
            format!("request \"{LIST}\""),
            format!("event \"{UPDATE}\""),
        ] {
            assert!(FIELD_KDL.contains(&declared), "スキーマに無い: {declared}");
        }
    }

    #[test]
    fn join_request_without_a_token_keeps_its_json() {
        let mut request = JoinRequest {
            owner: "mako".into(),
            name: "hq".into(),
            join_token: None,
        };
        let json = serde_json::json!({ "owner": "mako", "name": "hq" });
        assert_eq!(serde_json::to_value(&request).unwrap(), json);
        let read: JoinRequest = serde_json::from_value(json).unwrap();
        assert_eq!(read.join_token, None);

        // トークンは、デバッグの表示に出ない
        request.join_token = Some("secret".into());
        assert!(!format!("{request:?}").contains("secret"));
    }

    #[test]
    fn field_refusal_keeps_reasons() {
        assert!(matches!(
            into_set_reply(Err(field_refusal(FieldError::EmptySlotName))),
            SetReply::Refused { error } if error == "bad_request"
        ));
        assert!(matches!(
            into_set_reply(Err(field_refusal(FieldError::Stopped))),
            SetReply::Refused { error } if error == "stopped"
        ));
    }
}
