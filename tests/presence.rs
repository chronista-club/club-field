//! 結合テスト: 本物の QUIC で、field に入り、手元の Slave が自動で同期することを確かめる。
//! 後半は、QUIC で下流を待ち受ける中継（`Origin ──QUIC──▶ Relay ──QUIC──▶ Leaf`）。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use field::auth::{AuthPolicy, JwksStore};
use field::client::{FieldSlave, JoinError};
use field::core::{FieldKey, FieldSnapshot, Place};
use field::host::Host;
use field::protocol::{
    FEED, FieldServer, JOIN, JoinReply, JoinRequest, LIST, ListReply, NAMESPACE, PRESENCE,
    PROTOCOL_NAME, SET, SetReply, SetRequest,
};
use field::relay::RelayHandle;
use field::sync::{FeedAcceptor, Slave, SlotState, SlotUpdate, SyncError, proto};

mod common;
use common::{Issuer, claims, now, with};

const PATIENCE: Duration = Duration::from_secs(5);

fn mako_studio() -> FieldKey {
    FieldKey::new("mako", "studio")
}

fn state(rev: u64, value: Value) -> SlotState {
    SlotState::from_json(rev, &value)
}

async fn start() -> (Arc<Host>, FieldServer) {
    let host = Arc::new(Host::new());
    let server = FieldServer::start(host.clone(), "[::1]:0")
        .await
        .expect("サーバが立ち上がらない");
    (host, server)
}

async fn within<T>(what: &str, work: impl Future<Output = T>) -> T {
    tokio::time::timeout(PATIENCE, work)
        .await
        .unwrap_or_else(|_| panic!("時間切れ: {what}"))
}

async fn join(server: &FieldServer, key: &FieldKey) -> FieldSlave {
    within("入る", FieldSlave::join(server.local_addr(), key))
        .await
        .expect("入れない")
}

/// 手元の Slave が条件を満たすまで、変動を待つ
async fn until(slave: &mut Slave, what: &str, done: impl Fn(&Slave) -> bool) {
    within(what, async {
        while !done(slave) {
            if slave.changed().await.is_none() {
                panic!("外れた: {what}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn join_gets_snapshot() {
    let (host, server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 7).unwrap();
    field.set("light", json!(0.8)).await.unwrap();

    let slave = join(&server, &mako_studio()).await;
    let info = slave.info();
    assert_eq!(
        (
            info.owner.as_str(),
            info.name.as_str(),
            info.place,
            info.life
        ),
        ("mako", "studio", Place::Local, 7)
    );
    // 入った時点の状態は、待たずに手元にある
    assert_eq!(slave.get("light"), Some(state(1, json!(0.8))));
    assert_eq!(slave.get("camera"), None);

    server.shutdown().await;
}

#[tokio::test]
async fn origin_set_reaches_slave() {
    let (host, server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let mut slave = join(&server, &mako_studio()).await;

    field.set("camera", json!("wide")).await.unwrap();
    assert_eq!(
        within("変動", slave.changed()).await,
        Some(vec![SlotUpdate::from_json(1, "camera", 1, &json!("wide"))])
    );
    assert_eq!(slave.get("camera"), Some(state(1, json!("wide"))));

    server.shutdown().await;
}

#[tokio::test]
async fn slave_set_is_confirmed_by_origin_and_reaches_others() {
    let (host, server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let writer = join(&server, &mako_studio()).await;
    let mut other = join(&server, &mako_studio()).await;

    let confirmed = within("頼む", writer.set("light", json!(2))).await.unwrap();
    assert_eq!((confirmed.rev, confirmed.value()), (1, json!(2)));
    // 頼んだ側は、変動の知らせを待たずに確定した値を持つ
    assert_eq!(writer.get("light"), Some(state(1, json!(2))));
    // 正本（Origin）で確定している
    assert_eq!(
        field.status().await.unwrap().snapshot.slots.get("light"),
        Some(&state(1, json!(2)))
    );
    // ほかの Slave にも自動で届く
    until(&mut other, "ほかの Slave に届く", |slave| {
        slave.get("light") == Some(state(1, json!(2)))
    })
    .await;

    server.shutdown().await;
}

#[tokio::test]
async fn slots_merge_from_many_writers() {
    let (host, server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let mut a = join(&server, &mako_studio()).await;
    let mut b = join(&server, &mako_studio()).await;
    let mut watcher = join(&server, &mako_studio()).await;

    // 3 人（持ち主と、入っている 2 人）が、別々の要素と同じ要素を、入り混じって置き換える
    let by_owner = async {
        for i in 0..30 {
            field.set("light", json!(i)).await.unwrap();
        }
    };
    let by_a = async {
        for i in 0..30 {
            a.set("camera", json!(i)).await.unwrap();
        }
    };
    let by_b = async {
        for i in 0..30 {
            b.set("light", json!(-i)).await.unwrap();
            b.set("sound", json!(i)).await.unwrap();
        }
    };
    within("置き換える", async {
        tokio::join!(by_owner, by_a, by_b)
    })
    .await;

    // 落ち着けば、全員の手元が正本と同じになる
    let origin = field.status().await.unwrap().snapshot.slots;
    assert_eq!(origin["light"].rev, 60);
    assert_eq!(origin["camera"].rev, 30);
    assert_eq!(origin["sound"].rev, 30);
    for (who, slave) in [("a", &mut a), ("b", &mut b), ("watcher", &mut watcher)] {
        until(slave, who, |slave| slave.snapshot().slots == origin).await;
    }

    server.shutdown().await;
}

#[tokio::test]
async fn slow_consumer_slave_is_always_current() {
    let (host, server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let mut slave = join(&server, &mako_studio()).await;

    // 手元の利用者は changed() を呼ばないまま、200 回置き換わる
    for i in 1..=200 {
        field.set("light", json!(i)).await.unwrap();
    }
    // それでも Slave は裏で吸い上げ続け、最新になっている
    within("Slave が追いつく", async {
        while slave.get("light") != Some(state(200, json!(200))) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    // 利用者が見に来たときには、畳まれた最新の 1 つだけ
    assert_eq!(
        within("変動", slave.changed()).await,
        Some(vec![SlotUpdate::from_json(1, "light", 200, &json!(200))])
    );

    server.shutdown().await;
}

/// 中継: QUIC で入った Slave を、手元の別の Slave の配り手にする
#[tokio::test]
async fn relay_over_a_quic_slave() {
    let (host, server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let relay = join(&server, &mako_studio()).await;
    let mut downstream = Slave::follow(&*relay);

    // Origin の変動は、中継を経て下流に届く。rev は Origin が振ったまま
    let update = field.set("light", json!(1)).await.unwrap();
    until(&mut downstream, "下流に届く", |slave| {
        slave.get("light") == Some(state(update.rev, json!(1)))
    })
    .await;

    // 下流からの頼みは、中継を経て Origin で確定する
    let confirmed = within("下流から頼む", downstream.set("camera", json!("wide")))
        .await
        .unwrap();
    assert_eq!(
        field.status().await.unwrap().snapshot.slots.get("camera"),
        Some(&state(confirmed.rev, json!("wide")))
    );
    assert_eq!(
        relay.get("camera"),
        Some(state(confirmed.rev, json!("wide")))
    );
    assert_eq!(
        downstream.get("camera"),
        Some(state(confirmed.rev, json!("wide")))
    );

    // 中継が出ていくと、下流も外れる
    relay.leave().await;
    within("下流も外れる", async {
        while downstream.changed().await.is_some() {}
    })
    .await;

    server.shutdown().await;
}

#[tokio::test]
async fn join_missing_field_fails() {
    let (_host, server) = start().await;
    let refused = within(
        "入る",
        FieldSlave::join(server.local_addr(), &mako_studio()),
    )
    .await;
    assert!(
        matches!(&refused, Err(JoinError::Refused(reason)) if reason == "no_such_field"),
        "{:?}",
        refused.err()
    );
    server.shutdown().await;
}

#[tokio::test]
async fn leave_stops_delivery() {
    let (host, server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();

    let slave = join(&server, &mako_studio()).await;
    assert_eq!(field.status().await.unwrap().visitors, 1);

    // 手放す = 出ていく
    slave.leave().await;
    within("出ていったことが field に伝わる", async {
        while field.status().await.unwrap().visitors != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;

    // field は動き続ける
    assert!(field.set("light", json!(1)).await.is_ok());

    server.shutdown().await;
}

#[tokio::test]
async fn stop_drops_everyone() {
    let (host, server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();

    let mut slave = join(&server, &mako_studio()).await;
    field.stop().await;

    // 入っていた人には「止まった」が伝わる
    within("止まったことが伝わる", async {
        while slave.changed().await.is_some() {}
    })
    .await;
    assert!(slave.is_closed());
    assert_eq!(slave.set("light", json!(1)).await, Err(SyncError::Closed));

    // 止まった field には入れない
    let refused = within(
        "入る",
        FieldSlave::join(server.local_addr(), &mako_studio()),
    )
    .await;
    assert!(
        matches!(&refused, Err(JoinError::Refused(reason)) if reason == "stopped"),
        "{:?}",
        refused.err()
    );

    server.shutdown().await;
}

#[tokio::test]
async fn fields_are_independent() {
    let (host, server) = start().await;
    let studio = host.create(mako_studio(), Place::Local, 1).unwrap();
    let waki_key = FieldKey::new("waki", "studio");
    let waki = host.create(waki_key.clone(), Place::Cloud, 2).unwrap();

    let mut at_mako = join(&server, &mako_studio()).await;
    let mut at_waki = join(&server, &waki_key).await;
    assert_eq!(
        (at_waki.info().place, at_waki.info().life),
        (Place::Cloud, 2)
    );

    waki.set("light", json!(1)).await.unwrap();
    until(&mut at_waki, "waki に届く", |slave| {
        slave.get("light").is_some()
    })
    .await;
    assert_eq!(at_mako.get("light"), None);

    // mako の field を止めても、waki の field には届き続ける
    studio.stop().await;
    within("止まったことが伝わる", async {
        while at_mako.changed().await.is_some() {}
    })
    .await;
    waki.set("light", json!(2)).await.unwrap();
    until(&mut at_waki, "waki に届き続ける", |slave| {
        slave.get("light") == Some(state(2, json!(2)))
    })
    .await;

    server.shutdown().await;
}

#[tokio::test]
async fn bad_set_is_refused() {
    let (host, server) = start().await;
    host.create(mako_studio(), Place::Local, 1).unwrap();
    let slave = join(&server, &mako_studio()).await;
    assert_eq!(
        slave.set("", json!(1)).await,
        Err(SyncError::Refused("bad_request".into()))
    );
    server.shutdown().await;
}

/// プロトコルの決まり: 入る前に置き換えは頼めない
#[tokio::test]
async fn set_without_join_is_refused() {
    let (host, server) = start().await;
    host.create(mako_studio(), Place::Local, 1).unwrap();

    let client = unison::ProtocolClient::insecure_localhost().unwrap();
    within("つなぐ", client.connect(&server.local_addr().to_string()))
        .await
        .unwrap();
    let channel = within("開く", client.open_channel(PRESENCE)).await.unwrap();
    let reply: SetReply = within(
        "頼む",
        channel.request(SET, &SetRequest::from_json("light", &json!(1))),
    )
    .await
    .unwrap();
    assert!(
        matches!(&reply, SetReply::Refused { error } if error == "not_joined"),
        "{reply:?}"
    );

    // 同じ channel で 2 度は入れない
    let first: JoinReply = within(
        "入る",
        channel.request(
            JOIN,
            &JoinRequest {
                owner: "mako".into(),
                name: "studio".into(),
                join_token: None,
            },
        ),
    )
    .await
    .unwrap();
    assert!(matches!(first, JoinReply::Joined(_)), "{first:?}");
    let second: JoinReply = within(
        "もう一度入る",
        channel.request(
            JOIN,
            &JoinRequest {
                owner: "mako".into(),
                name: "studio".into(),
                join_token: None,
            },
        ),
    )
    .await
    .unwrap();
    assert!(
        matches!(&second, JoinReply::Refused { error } if error == "already_joined"),
        "{second:?}"
    );

    let _ = client.disconnect().await;
    server.shutdown().await;
}

/// 1 つの Slave から（たとえば中継が下流の頼みをまとめて）大量の頼みを一度に出しても、
/// 黙って捨てられずに全部確定する
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_concurrent_sets_are_all_confirmed() {
    const SETS: u64 = 3000;
    let (host, server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let slave = Arc::new(join(&server, &mako_studio()).await);

    let mut sets = tokio::task::JoinSet::new();
    for i in 0..SETS {
        let slave = slave.clone();
        sets.spawn(async move { slave.set("light", json!(i)).await });
    }
    let confirmed = tokio::time::timeout(Duration::from_secs(20), sets.join_all())
        .await
        .expect("時間切れ: 頼みが捨てられた");
    assert!(
        confirmed.iter().all(Result::is_ok),
        "確定しなかった頼みがある"
    );
    assert_eq!(
        field.status().await.unwrap().snapshot.slots["light"].rev,
        SETS
    );

    server.shutdown().await;
}

/// feed を受け取らないクライアントは、最初の変動を書こうとした時点で外される。
/// 入ったまま置き換えを頼み続けることはできない
#[tokio::test]
async fn client_without_feed_is_dropped() {
    let (host, server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();

    // feed の受け口を置かずに入る
    let client = unison::ProtocolClient::insecure_localhost().unwrap();
    within("つなぐ", client.connect(&server.local_addr().to_string()))
        .await
        .unwrap();
    let channel = within("開く", client.open_channel(PRESENCE)).await.unwrap();
    let reply: JoinReply = within(
        "入る",
        channel.request(
            JOIN,
            &JoinRequest {
                owner: "mako".into(),
                name: "studio".into(),
                join_token: None,
            },
        ),
    )
    .await
    .unwrap();
    assert!(matches!(reply, JoinReply::Joined(_)), "{reply:?}");

    // 持ち主が置き換え続けると、feed に書けなくなった時点で外される
    within("外される", async {
        let mut i = 0;
        while field.status().await.unwrap().visitors != 0 {
            field.set("light", json!(i)).await.unwrap();
            i += 1;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    // presence も閉じているので、頼みは届かない
    let after: Result<SetReply, _> = within(
        "頼む",
        channel.request(SET, &SetRequest::from_json("light", &json!(-1))),
    )
    .await;
    assert!(after.is_err(), "{after:?}");

    let _ = client.disconnect().await;
    server.shutdown().await;
}

/// 入るのに途中で失敗しても（ここでは presence を持たないサーバ）、つながりは残らない
#[tokio::test]
async fn failed_join_leaves_no_connection() {
    let server = Arc::new(unison::ProtocolServer::with_identity(
        "not-field",
        "0.0.0",
        "example.not_field",
    ));
    let handle = server
        .clone()
        .listener("[::1]:0")
        .spawn()
        .await
        .expect("サーバが立ち上がらない");

    let failed = within(
        "入る",
        FieldSlave::join(handle.local_addr(), &mako_studio()),
    )
    .await;
    assert!(
        matches!(failed, Err(JoinError::Network(_))),
        "{:?}",
        failed.err()
    );
    within("つながりが閉じる", async {
        while server.active_connection_count().await != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;

    let _ = handle.shutdown().await;
}

// ── 中継: QUIC で下流を待ち受ける ─────────────────────────────

/// 上流（`upstream` で待ち受けている field、または中継）に入り、中継として下流を待ち受ける
async fn start_relay(upstream: &FieldServer, key: &FieldKey) -> (RelayHandle, FieldServer) {
    let slave = join(upstream, key).await;
    let host = Arc::new(Host::new());
    let relay = host.relay(slave).expect("中継を置けない");
    let server = FieldServer::start(host, "[::1]:0")
        .await
        .expect("中継が待ち受けられない");
    (relay, server)
}

/// 中継に入ろうとして断られた理由
async fn refused_reason(server: &FieldServer, key: &FieldKey) -> String {
    match within("入る", FieldSlave::join(server.local_addr(), key)).await {
        Err(JoinError::Refused(reason)) => reason,
        Err(other) => panic!("断られずに失敗した: {other}"),
        Ok(_) => panic!("入れてしまった"),
    }
}

/// 手元の Slave に「止まった」が伝わるまで待つ
async fn until_dropped(slave: &mut Slave, what: &str) {
    within(what, async { while slave.changed().await.is_some() {} }).await;
    assert!(slave.is_closed(), "{what}");
}

/// field の側で、入っている人の数が `count` になるまで待つ
async fn until_visitors(field: &field::runtime::FieldHandle, count: usize) {
    within("入っている人の数", async {
        while field.status().await.unwrap().visitors != count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn relay_delivers_origin_updates_downstream() {
    let (host, origin_server) = start().await;
    let field = host.create(mako_studio(), Place::Cloud, 7).unwrap();
    field.set("light", json!(0.8)).await.unwrap();
    let (relay, relay_server) = start_relay(&origin_server, &mako_studio()).await;

    let mut leaf = join(&relay_server, &mako_studio()).await;
    // 中継を通して入っても、名札と代は field のもの。入った時点の状態は待たずに手元にある
    assert_eq!(
        (
            leaf.info().owner.as_str(),
            leaf.info().place,
            leaf.info().life
        ),
        ("mako", Place::Cloud, 7)
    );
    assert_eq!(leaf.get("light"), Some(state(1, json!(0.8))));
    assert_eq!(relay.visitors(), 1);
    // Origin から見ると、入っているのは中継 1 人だけ
    assert_eq!(field.status().await.unwrap().visitors, 1);

    // Origin の変動は、中継を経て自動で届く。rev は Origin が振ったまま
    field.set("light", json!(0.5)).await.unwrap();
    field.set("camera", json!("wide")).await.unwrap();
    let origin = field.status().await.unwrap().snapshot.slots;
    until(&mut leaf, "中継を経て届く", |slave| {
        slave.snapshot().slots == origin
    })
    .await;
    assert_eq!(leaf.get("light"), Some(state(2, json!(0.5))));

    // 中継に無い field には入れない
    assert_eq!(
        refused_reason(&relay_server, &FieldKey::new("waki", "studio")).await,
        "no_such_field"
    );

    relay_server.shutdown().await;
    origin_server.shutdown().await;
}

#[tokio::test]
async fn leaf_set_through_relay_reaches_everyone() {
    let (host, origin_server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let (relay, relay_server) = start_relay(&origin_server, &mako_studio()).await;
    let writer = join(&relay_server, &mako_studio()).await;
    let mut other_leaf = join(&relay_server, &mako_studio()).await;
    let mut direct = join(&origin_server, &mako_studio()).await;

    let confirmed = within("中継を経て頼む", writer.set("light", json!(2)))
        .await
        .unwrap();
    assert_eq!((confirmed.rev, confirmed.value()), (1, json!(2)));
    // Origin で確定し、応答の道で中継にも頼んだ人にも合流している
    assert_eq!(
        field.status().await.unwrap().snapshot.slots.get("light"),
        Some(&state(1, json!(2)))
    );
    assert_eq!(
        relay.snapshot().unwrap().slots.get("light"),
        Some(&state(1, json!(2)))
    );
    assert_eq!(writer.get("light"), Some(state(1, json!(2))));
    // 中継を通して入っている別の人にも、Origin に直接入っている人にも届く
    for (who, slave) in [
        ("別の Leaf", &mut other_leaf),
        ("直結の Slave", &mut direct),
    ] {
        until(slave, who, |slave| {
            slave.get("light") == Some(state(1, json!(2)))
        })
        .await;
    }

    // 空の要素名は、中継が上流へ運ぶ前に断る
    assert_eq!(
        writer.set("", json!(1)).await,
        Err(SyncError::Refused("bad_request".into()))
    );

    relay_server.shutdown().await;
    origin_server.shutdown().await;
}

#[tokio::test]
async fn concurrent_leaf_sets_converge() {
    let (host, origin_server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let (relay, relay_server) = start_relay(&origin_server, &mako_studio()).await;
    let mut a = join(&relay_server, &mako_studio()).await;
    let mut b = join(&relay_server, &mako_studio()).await;
    let mut direct = join(&origin_server, &mako_studio()).await;

    // 持ち主・中継を通した 2 人・直結の 1 人が、同じ要素と別々の要素を、入り混じって置き換える
    let by_owner = async {
        for i in 0..30 {
            field.set("light", json!(i)).await.unwrap();
        }
    };
    let by_a = async {
        for i in 0..30 {
            a.set("light", json!(-i)).await.unwrap();
            a.set("camera", json!(i)).await.unwrap();
        }
    };
    let by_b = async {
        for i in 0..30 {
            b.set("light", json!(100 + i)).await.unwrap();
        }
    };
    let by_direct = async {
        for i in 0..30 {
            direct.set("sound", json!(i)).await.unwrap();
        }
    };
    within("置き換える", async {
        tokio::join!(by_owner, by_a, by_b, by_direct)
    })
    .await;

    // 落ち着けば、全員の手元が Origin の確定値と同じになる
    let origin = field.status().await.unwrap().snapshot.slots;
    assert_eq!(origin["light"].rev, 90);
    assert_eq!(origin["camera"].rev, 30);
    assert_eq!(origin["sound"].rev, 30);
    for (who, slave) in [("a", &mut a), ("b", &mut b), ("直結", &mut direct)] {
        until(slave, who, |slave| slave.snapshot().slots == origin).await;
    }
    within("中継が揃う", async {
        while relay.snapshot().unwrap().slots != origin {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;

    relay_server.shutdown().await;
    origin_server.shutdown().await;
}

#[tokio::test]
async fn leaf_leaving_keeps_others_running() {
    let (host, origin_server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let (relay, relay_server) = start_relay(&origin_server, &mako_studio()).await;
    let leaving = join(&relay_server, &mako_studio()).await;
    let mut staying = join(&relay_server, &mako_studio()).await;
    assert_eq!(relay.visitors(), 2);

    leaving.leave().await;
    within("出ていったことが中継に伝わる", async {
        while relay.visitors() != 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;

    // 中継も Origin も、残った Leaf も動き続ける
    assert!(!relay.is_stopped());
    assert_eq!(field.status().await.unwrap().visitors, 1);
    field.set("light", json!(1)).await.unwrap();
    until(&mut staying, "残った Leaf に届く", |slave| {
        slave.get("light") == Some(state(1, json!(1)))
    })
    .await;
    assert!(staying.set("camera", json!(2)).await.is_ok());

    relay_server.shutdown().await;
    origin_server.shutdown().await;
}

#[tokio::test]
async fn relay_stop_drops_only_its_leaves() {
    let (host, origin_server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let (relay, relay_server) = start_relay(&origin_server, &mako_studio()).await;
    let mut leaf = join(&relay_server, &mako_studio()).await;
    let mut direct = join(&origin_server, &mako_studio()).await;
    until_visitors(&field, 2).await;

    relay.stop().await;
    // 中継の下流には「止まった」が伝わる
    until_dropped(&mut leaf, "Leaf が外れる").await;
    assert_eq!(leaf.set("light", json!(1)).await, Err(SyncError::Closed));
    // 中継は上流から出ていった。Origin と直結の Slave は動き続ける
    until_visitors(&field, 1).await;
    field.set("light", json!(1)).await.unwrap();
    until(&mut direct, "直結の Slave に届く", |slave| {
        slave.get("light") == Some(state(1, json!(1)))
    })
    .await;
    // 止まった中継には入れない
    assert_eq!(
        refused_reason(&relay_server, &mako_studio()).await,
        "stopped"
    );

    relay_server.shutdown().await;
    origin_server.shutdown().await;
}

#[tokio::test]
async fn origin_stop_reaches_leaves_through_relay() {
    let (host, origin_server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let (relay, relay_server) = start_relay(&origin_server, &mako_studio()).await;
    let mut leaf = join(&relay_server, &mako_studio()).await;
    let mut watching = relay.observe().unwrap();

    field.stop().await;
    // 中継にも、中継の下流にも「止まった」が伝わる
    within("中継が外れる", async {
        while watching.next().await.is_some() {}
    })
    .await;
    assert!(relay.is_stopped());
    until_dropped(&mut leaf, "Leaf が外れる").await;
    // 止まった中継には入れない
    assert_eq!(
        refused_reason(&relay_server, &mako_studio()).await,
        "stopped"
    );

    relay.stop().await;
    relay_server.shutdown().await;
    origin_server.shutdown().await;
}

/// `Origin ──QUIC──▶ Relay 1 ──QUIC──▶ Relay 2 ──QUIC──▶ Leaf`
#[tokio::test]
async fn relay_chain_over_quic() {
    let (host, origin_server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let (first, first_server) = start_relay(&origin_server, &mako_studio()).await;
    let (second, second_server) = start_relay(&first_server, &mako_studio()).await;
    let mut leaf = join(&second_server, &mako_studio()).await;

    // 下りの道: Origin の変動は 2 段の中継を経て届く
    field.set("light", json!(1)).await.unwrap();
    until(&mut leaf, "3 段めに届く", |slave| {
        slave.get("light") == Some(state(1, json!(1)))
    })
    .await;

    // 上りの道: Leaf の頼みは 2 段の中継を経て Origin で確定し、各段に合流する
    let confirmed = within("3 段めから頼む", leaf.set("camera", json!("wide")))
        .await
        .unwrap();
    assert_eq!(confirmed.rev, 1);
    assert_eq!(
        field.status().await.unwrap().snapshot.slots.get("camera"),
        Some(&state(1, json!("wide")))
    );
    for (who, relay) in [("Relay 1", &first), ("Relay 2", &second)] {
        assert_eq!(
            relay.snapshot().unwrap().slots.get("camera"),
            Some(&state(1, json!("wide"))),
            "{who}"
        );
    }
    assert_eq!(leaf.get("camera"), Some(state(1, json!("wide"))));

    // 真ん中の中継が止まると、その先は外れる。手前の中継と Origin は動き続ける
    second.stop().await;
    until_dropped(&mut leaf, "Leaf が外れる").await;
    assert!(!first.is_stopped());
    assert!(first.set("light", json!(2)).await.is_ok());

    second_server.shutdown().await;
    first.stop().await;
    first_server.shutdown().await;
    origin_server.shutdown().await;
}

/// 偽の上流（field の代わり）。`slow` という要素の頼みにだけ返事をせず、届いたことを知らせる。
/// それ以外の頼みは、空の要素名でも何でも確定させる
async fn start_stalling_upstream() -> (
    unison::network::server::ServerHandle,
    Arc<tokio::sync::Notify>,
) {
    use unison::network::{MessageType, UnisonChannel};

    let heard_slow = Arc::new(tokio::sync::Notify::new());
    let server = unison::ProtocolServer::with_identity(PROTOCOL_NAME, "0.0.0", NAMESPACE);
    let heard = heard_slow.clone();
    server
        .register_channel(PRESENCE, move |ctx, stream| {
            let heard = heard.clone();
            async move {
                let channel = UnisonChannel::new(stream);
                let mut rev = 0;
                // feed は開いたまま持っておく（何も書かない）
                let mut _feed = None;
                loop {
                    let Ok(message) = channel.recv().await else {
                        return Ok(());
                    };
                    if message.msg_type != MessageType::Request {
                        continue;
                    }
                    match message.method.as_str() {
                        JOIN => {
                            _feed = Some(ctx.open_server_stream(FEED).await?);
                            let snapshot = FieldSnapshot {
                                owner: "mako".into(),
                                name: "studio".into(),
                                place: Place::Local,
                                life: 1,
                                slots: BTreeMap::new(),
                            };
                            channel
                                .send_response(message.id, JOIN, &JoinReply::Joined(snapshot))
                                .await?;
                        }
                        SET => {
                            let request: SetRequest =
                                serde_json::from_value(message.payload_as_value()?).unwrap();
                            if request.slot == "slow" {
                                heard.notify_one();
                                continue;
                            }
                            rev += 1;
                            let update =
                                SlotUpdate::from_bytes(1, request.slot, rev, request.payload);
                            channel
                                .send_response(message.id, SET, &SetReply::Set(update))
                                .await?;
                        }
                        _ => {}
                    }
                }
            }
        })
        .await;
    let handle = Arc::new(server)
        .listener("[::1]:0")
        .spawn()
        .await
        .expect("偽の上流が立ち上がらない");
    (handle, heard_slow)
}

/// 中継が、ある Leaf の頼みで上流の返事を待っていても、ほかの Leaf は入れて、頼める
#[tokio::test]
async fn relay_waiting_upstream_holds_up_no_other_leaf() {
    let (upstream, heard_slow) = start_stalling_upstream().await;
    let slave = within(
        "上流に入る",
        FieldSlave::join(upstream.local_addr(), &mako_studio()),
    )
    .await
    .unwrap();
    let host = Arc::new(Host::new());
    let relay = host.relay(slave).unwrap();
    let relay_server = FieldServer::start(host, "[::1]:0").await.unwrap();

    let stuck = Arc::new(join(&relay_server, &mako_studio()).await);
    let slow = tokio::spawn({
        let stuck = stuck.clone();
        async move { stuck.set("slow", json!(1)).await }
    });
    // 頼みが中継を経て上流に届き、中継が上流の返事を待ち始めるまで
    within("頼みが上流に届く", heard_slow.notified()).await;
    assert!(!slow.is_finished());

    let other = join(&relay_server, &mako_studio()).await;
    let fast = within("ほかの Leaf の頼み", other.set("fast", json!(2)))
        .await
        .unwrap();
    assert_eq!((fast.rev, fast.value()), (1, json!(2)));
    assert!(!slow.is_finished());
    // 偽の上流は空の要素名でも確定させる。断られるのは、中継が上流へ運ぶ前に断るから
    assert_eq!(
        other.set("", json!(1)).await,
        Err(SyncError::Refused("bad_request".into()))
    );

    // 中継が止まると、返事を待っていた頼みも終わる（上流の時間切れを待たない）
    relay.stop().await;
    let slow = within("待っていた頼みが終わる", slow).await.unwrap();
    assert!(slow.is_err(), "{slow:?}");

    relay_server.shutdown().await;
    let _ = upstream.shutdown().await;
}

// ── 値のバイト列 ─────────────────────────────────────────

/// JSON でないバイト列（protobuf の varint の形）
const RAW: &[u8] = &[0x08, 0x96, 0x01];

/// protobuf の値の例。unison の wire の型（SlotEntryProto）を借りる
fn mesh_message() -> proto::SlotEntryProto {
    proto::SlotEntryProto {
        slot: "inner".into(),
        rev: 9,
        payload: vec![1, 2, 3],
        ..Default::default()
    }
}

/// 手元の Slave の要素を、protobuf として写さずに読む
fn read_mesh(slave: &Slave) -> Option<(String, u64, Vec<u8>)> {
    slave.with_slot("mesh", |state| {
        let view = state
            .decode_view::<proto::SlotEntryProtoView>()
            .expect("protobuf として読めない");
        (view.slot.to_string(), view.rev, view.payload.to_vec())
    })
}

/// 持ち主が置き換えたバイト列は、feed（buffa）を通って、直に入った人にも、中継を経た人にも、そのまま届く
#[tokio::test]
async fn bytes_reach_slaves_through_feed_as_is() {
    let (host, origin_server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let (_relay, relay_server) = start_relay(&origin_server, &mako_studio()).await;
    let mut direct = join(&origin_server, &mako_studio()).await;
    let mut leaf = join(&relay_server, &mako_studio()).await;

    let message = SetRequest::from_proto("mesh", &mesh_message());
    field
        .set_bytes("mesh", message.payload.clone())
        .await
        .unwrap();
    field.set_bytes("raw", RAW).await.unwrap();

    for (slave, who) in [(&mut direct, "直に入った人"), (&mut leaf, "中継を経た人")] {
        until(slave, who, |slave| {
            slave.get("mesh").is_some() && slave.get("raw").is_some()
        })
        .await;
        assert_eq!(
            slave.get("mesh"),
            Some(SlotState::from_bytes(1, message.payload.clone())),
            "{who}"
        );
        assert_eq!(
            slave.get("raw"),
            Some(SlotState::from_bytes(1, RAW)),
            "{who}"
        );
        assert_eq!(
            read_mesh(slave),
            Some(("inner".to_string(), 9, vec![1, 2, 3])),
            "{who}"
        );
    }

    relay_server.shutdown().await;
    origin_server.shutdown().await;
}

/// JSON の値で置き換えたもの（`set(Value)` が作る、詰めた JSON）は、presence（JSON の道）を通っても
/// 同じバイト列に戻る。後から入った人の写しも、頼んだ人の応答も、正本とバイト単位で同じ（設計の D18）
#[tokio::test]
async fn json_values_keep_bytes_through_presence() {
    let (host, server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let value = json!({ "b": 1, "a": [1.5, "x", null], "c": { "z": true, "y": -2 } });
    field.set("scene", value.clone()).await.unwrap();

    // 後から入った人は、Join の応答（JSON）で受け取る
    let late = join(&server, &mako_studio()).await;
    let origin = || async { field.status().await.unwrap().snapshot.slots["scene"].clone() };
    assert_eq!(late.get("scene"), Some(origin().await));

    // 入った人が頼むと、Set（JSON）で運ばれ、応答（JSON）で戻る
    let confirmed = within("頼む", late.set("scene", value.clone()))
        .await
        .unwrap();
    assert_eq!(confirmed.rev, 2);
    assert_eq!(&confirmed.payload, origin().await.bytes());
    assert_eq!(late.get("scene"), Some(origin().await));

    server.shutdown().await;
}

/// presence の `Set` を buffa の形（`SetRequestProto`）で送る。
/// field の presence は JSON の channel なので、組み立て済みのバイト列をそのまま載せる
struct ProtoSet(Vec<u8>);

impl unison::codec::Encodable<unison::codec::JsonCodec> for ProtoSet {
    fn encode(&self) -> Result<Vec<u8>, unison::codec::CodecError> {
        Ok(self.0.clone())
    }
}

/// presence に buffa の形で届いた `Set` の値は、JSON に戻されず、そのバイト列のまま正本になる
#[tokio::test]
async fn proto_set_on_presence_keeps_bytes() {
    let (host, server) = start().await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let mut other = join(&server, &mako_studio()).await;

    let client = unison::ProtocolClient::insecure_localhost().unwrap();
    // feed の受け口を置いておく（受け取れないと、field は feed に書けず presence を閉じる）
    let feed = FeedAcceptor::register(&client, FEED).await;
    within("つなぐ", client.connect(&server.local_addr().to_string()))
        .await
        .unwrap();
    let channel = within("開く", client.open_channel(PRESENCE)).await.unwrap();
    let joined: JoinReply = within(
        "入る",
        channel.request(
            JOIN,
            &JoinRequest {
                owner: "mako".into(),
                name: "studio".into(),
                join_token: None,
            },
        ),
    )
    .await
    .unwrap();
    assert!(matches!(joined, JoinReply::Joined(_)), "{joined:?}");
    let _feed = feed.wait(PATIENCE).await.expect("feed が開かれない");

    let request = SetRequest::from_bytes("raw", RAW);
    let wire =
        <SetRequest as unison::codec::Encodable<unison::codec::ProtoCodec>>::encode(&request)
            .unwrap();
    let reply: SetReply = within("頼む", channel.request(SET, &ProtoSet(wire)))
        .await
        .unwrap();
    assert!(
        matches!(&reply, SetReply::Set(update) if update.rev == 1),
        "{reply:?}"
    );
    // 正本は、送ったバイト列そのもの
    assert_eq!(
        field.status().await.unwrap().snapshot.slots.get("raw"),
        Some(&SlotState::from_bytes(1, RAW))
    );
    // ほかに入っている人にも、feed でそのまま届く
    until(&mut other, "feed", |slave| slave.get("raw").is_some()).await;
    assert_eq!(other.get("raw"), Some(SlotState::from_bytes(1, RAW)));

    let _ = client.disconnect().await;
    server.shutdown().await;
}

// ── 手元の field（`~<name>`、持ち主が空） ─────────────────────

#[tokio::test]
async fn local_shorthand_join_set_and_relay_over_quic() {
    let studio = FieldKey::parse("~studio").unwrap();
    assert_eq!(studio, FieldKey::new("", "studio"));
    let (host, origin_server) = start().await;
    let field = host.create(studio.clone(), Place::Local, 3).unwrap();
    field.set("light", json!(0.8)).await.unwrap();

    // Join: 持ち主が空でも入れる。名札も持ち主は空のまま
    let mut watcher = join(&origin_server, &studio).await;
    assert_eq!(
        (watcher.info().owner.as_str(), watcher.info().name.as_str()),
        ("", "studio")
    );
    assert_eq!(watcher.get("light"), Some(state(1, json!(0.8))));

    // Set: 入っている人の頼みが Origin で確定し、ほかの人にも届く
    let writer = join(&origin_server, &studio).await;
    let confirmed = within("頼む", writer.set("light", json!(0.5)))
        .await
        .unwrap();
    assert_eq!(confirmed.rev, 2);
    until(&mut watcher, "ほかの人に届く", |slave| {
        slave.get("light") == Some(state(2, json!(0.5)))
    })
    .await;

    // Relay: 中継も同じ鍵（`~studio`）で下流を入れ、下流の頼みも Origin で確定する
    let (relay, relay_server) = start_relay(&origin_server, &studio).await;
    assert_eq!(relay.key(), &studio);
    let leaf = join(&relay_server, &studio).await;
    assert_eq!(leaf.get("light"), Some(state(2, json!(0.5))));
    let confirmed = within("中継を経て頼む", leaf.set("camera", json!("wide")))
        .await
        .unwrap();
    assert_eq!(
        field.status().await.unwrap().snapshot.slots.get("camera"),
        Some(&state(confirmed.rev, json!("wide")))
    );

    // 持ち主の違う同じ名前（`@mako~studio`）は別物で、入れない
    assert_eq!(
        refused_reason(&origin_server, &mako_studio()).await,
        "no_such_field"
    );

    drop((writer, leaf, watcher));
    relay_server.shutdown().await;
    origin_server.shutdown().await;
}

#[tokio::test]
async fn join_with_empty_name_is_refused() {
    let (host, server) = start().await;
    host.create(FieldKey::parse("~studio").unwrap(), Place::Local, 1)
        .unwrap();
    // 名前が空の field は作れないので、名前が空では入れない
    assert!(host.create(FieldKey::new("", ""), Place::Local, 1).is_err());
    for key in [FieldKey::new("", ""), FieldKey::new("mako", "")] {
        assert_eq!(refused_reason(&server, &key).await, "no_such_field");
    }
    server.shutdown().await;
}

// ── List: この入口が置いている field の一覧（Join の前に名前を知る） ─────

fn hq() -> FieldKey {
    FieldKey::parse("~hq").unwrap()
}

/// `List` を生の channel で呼び、応答の JSON をそのまま返す（クライアント 3 つが読む形の確かめ）
async fn list_json(server: &FieldServer) -> Value {
    let client = unison::ProtocolClient::insecure_localhost().unwrap();
    within("つなぐ", client.connect(&server.local_addr().to_string()))
        .await
        .unwrap();
    let channel = within("開く", client.open_channel(PRESENCE)).await.unwrap();
    let reply: Value = within("一覧を頼む", channel.request(LIST, &json!({})))
        .await
        .unwrap();
    let _ = client.disconnect().await;
    reply
}

async fn list(server: &FieldServer) -> Vec<FieldKey> {
    within("一覧", FieldSlave::list(server.local_addr()))
        .await
        .expect("一覧を取れない")
}

#[tokio::test]
async fn list_on_empty_host_is_empty() {
    let (_host, server) = start().await;
    assert!(list(&server).await.is_empty());
    assert_eq!(list_json(&server).await, json!({ "fields": [] }));
    server.shutdown().await;
}

#[tokio::test]
async fn list_returns_the_single_local_field() {
    let (host, server) = start().await;
    host.create(hq(), Place::Local, 1).unwrap();
    assert_eq!(list(&server).await, [hq()]);
    // JSON の形は厳密に `{"fields":[{"owner":"","name":"hq"}]}`
    assert_eq!(
        list_json(&server).await,
        json!({ "fields": [{ "owner": "", "name": "hq" }] })
    );
    server.shutdown().await;
}

#[tokio::test]
async fn list_returns_fields_and_relays_in_key_order() {
    // 上流に @mako~studio。下流の入れ物に、field 2 つと、その中継を並べる
    let (upstream_host, upstream) = start().await;
    upstream_host
        .create(mako_studio(), Place::Local, 1)
        .unwrap();
    let (host, server) = start().await;
    host.create(FieldKey::new("waki", "live"), Place::Cloud, 1)
        .unwrap();
    host.relay(join(&upstream, &mako_studio()).await)
        .expect("中継を置けない");
    host.create(hq(), Place::Local, 1).unwrap();

    assert_eq!(
        list(&server).await,
        [hq(), mako_studio(), FieldKey::new("waki", "live")]
    );
    assert_eq!(
        list_json(&server).await,
        json!({ "fields": [
            { "owner": "", "name": "hq" },
            { "owner": "mako", "name": "studio" },
            { "owner": "waki", "name": "live" },
        ] })
    );
    server.shutdown().await;
    upstream.shutdown().await;
}

#[tokio::test]
async fn list_leaves_no_connection() {
    let (host, server) = start().await;
    host.create(hq(), Place::Local, 1).unwrap();
    assert_eq!(list(&server).await, [hq()]);
    // 一覧の後に入っている人はいない（List は入ることではない）
    assert_eq!(host.get(&hq()).unwrap().status().await.unwrap().visitors, 0);
    server.shutdown().await;
}

#[tokio::test]
async fn list_from_non_field_server_fails_and_leaves_no_connection() {
    let server = Arc::new(unison::ProtocolServer::with_identity(
        "not-field",
        "0.0.0",
        "example.not_field",
    ));
    let handle = server
        .clone()
        .listener("[::1]:0")
        .spawn()
        .await
        .expect("サーバが立ち上がらない");
    let failed = within("一覧", FieldSlave::list(handle.local_addr())).await;
    assert!(
        matches!(failed, Err(JoinError::Network(_))),
        "{:?}",
        failed.ok()
    );
    within("つながりが閉じる", async {
        while server.active_connection_count().await != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let _ = handle.shutdown().await;
}

/// Lnx / Ladyland / DarkNight の入り方: 同じ presence で List → Join → Set（→ List も答える）
#[tokio::test]
async fn list_then_join_then_set_on_one_presence() {
    let (host, server) = start().await;
    let field = host.create(hq(), Place::Local, 1).unwrap();
    let mut other = join(&server, &hq()).await;

    let client = unison::ProtocolClient::insecure_localhost().unwrap();
    let feed = FeedAcceptor::register(&client, FEED).await;
    within("つなぐ", client.connect(&server.local_addr().to_string()))
        .await
        .unwrap();
    let channel = within("開く", client.open_channel(PRESENCE)).await.unwrap();

    // List: 入っていなくても答える
    let listed: ListReply = within("一覧", channel.request(LIST, &json!({})))
        .await
        .unwrap();
    assert_eq!(listed.fields, [hq()]);

    // 一覧の先頭に、同じ channel のまま入る
    let target = &listed.fields[0];
    let joined: JoinReply = within(
        "入る",
        channel.request(
            JOIN,
            &JoinRequest {
                owner: target.owner.clone(),
                name: target.name.clone(),
                join_token: None,
            },
        ),
    )
    .await
    .unwrap();
    assert!(matches!(joined, JoinReply::Joined(_)), "{joined:?}");
    let _feed = feed.wait(PATIENCE).await.expect("feed が開かれない");

    let reply: SetReply = within(
        "頼む",
        channel.request(SET, &SetRequest::from_json("light", &json!(0.8))),
    )
    .await
    .unwrap();
    assert!(
        matches!(&reply, SetReply::Set(update) if update.rev == 1),
        "{reply:?}"
    );
    until(&mut other, "ほかの人に届く", |slave| {
        slave.get("light") == Some(state(1, json!(0.8)))
    })
    .await;

    // 入った後も List は答え、入っていることは変わらない（もう一度 Set が通る）
    let listed: ListReply = within("入った後の一覧", channel.request(LIST, &json!({})))
        .await
        .unwrap();
    assert_eq!(listed.fields, [hq()]);
    let reply: SetReply = within(
        "もう一度頼む",
        channel.request(SET, &SetRequest::from_json("light", &json!(0.5))),
    )
    .await
    .unwrap();
    assert!(
        matches!(&reply, SetReply::Set(update) if update.rev == 2),
        "{reply:?}"
    );
    assert_eq!(field.status().await.unwrap().visitors, 2);

    let _ = client.disconnect().await;
    drop(other);
    server.shutdown().await;
}

// ── 認可（join_token）とロール ─────────────────────────────

const STUDIO: &str = "@mako~studio";

fn policy(issuer: &Issuer) -> AuthPolicy {
    AuthPolicy::Jwks(Arc::new(JwksStore::from_json(&issuer.jwks()).unwrap()))
}

async fn start_guarded(issuer: &Issuer) -> (Arc<Host>, FieldServer) {
    let host = Arc::new(Host::new());
    let server = FieldServer::start_with_auth(host.clone(), "[::1]:0", policy(issuer))
        .await
        .expect("サーバが立ち上がらない");
    (host, server)
}

async fn try_join(server: &FieldServer, token: Option<&str>) -> Result<FieldSlave, JoinError> {
    let key = mako_studio();
    let joining = FieldSlave::join_with_token(server.local_addr(), &key, token);
    within("入る", joining).await
}

/// `role` / `sub` のトークンで `@mako~studio` に入る
async fn join_as(server: &FieldServer, issuer: &Issuer, role: &str, sub: &str) -> FieldSlave {
    try_join(server, Some(&issuer.admit(STUDIO, role, sub)))
        .await
        .expect("トークンがあるのに入れない")
}

async fn until_value(slave: &mut Slave, slot: &str, value: Value) {
    until(slave, slot, |slave| {
        slave.get(slot).map(|state| state.value()) == Some(value.clone())
    })
    .await;
}

async fn assert_forbidden(slave: &Slave, slot: &str) {
    assert_eq!(
        within("断られる", slave.set(slot, json!("bad"))).await,
        Err(SyncError::Refused("forbidden".into())),
        "{slot}"
    );
}

#[tokio::test]
async fn guarded_field_refuses_bad_tokens_as_unauthorized() {
    let issuer = Issuer::new("k1");
    let (host, server) = start_guarded(&issuer).await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let good = claims(STUDIO, "performer", "usr_mako");

    for (what, token) in [
        ("無い", None),
        ("トークンではない", Some("not-a-token".to_string())),
        (
            "別の鍵の署名",
            Some(Issuer::new("k1").admit(STUDIO, "performer", "usr_mako")),
        ),
        (
            "別の field",
            Some(issuer.admit("@mako~live", "performer", "usr_mako")),
        ),
        (
            "期限切れ",
            Some(issuer.token(&with(good, "exp", json!(now() - 60)))),
        ),
    ] {
        let refused = try_join(&server, token.as_deref()).await;
        assert!(
            matches!(&refused, Err(JoinError::Refused(reason)) if reason == "unauthorized"),
            "{what}: {:?}",
            refused.err()
        );
    }
    assert_eq!(field.status().await.unwrap().visitors, 0);

    // 無い field でも、認可が先（`no_such_field` とは言わない）
    let nowhere = FieldKey::new("mako", "nowhere");
    assert_eq!(refused_reason(&server, &nowhere).await, "unauthorized");
    // 一覧は、入る前の案内なので誰にでも答える
    assert_eq!(list(&server).await, [mako_studio()]);
    // 正しいトークンなら入れる
    join_as(&server, &issuer, "performer", "usr_mako").await;

    server.shutdown().await;
}

#[tokio::test]
async fn performers_share_the_stage() {
    let issuer = Issuer::new("k1");
    let (host, server) = start_guarded(&issuer).await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    // 同じ人の 2 つのセッション（Ladyland と DarkNight）
    let mut ladyland = join_as(&server, &issuer, "performer", "usr_mako").await;
    let mut darknight = join_as(&server, &issuer, "performer", "usr_mako").await;
    until_visitors(&field, 2).await;

    ladyland.set("light", json!(0.8)).await.unwrap();
    darknight.set("sound", json!("drop")).await.unwrap();
    until_value(&mut darknight, "light", json!(0.8)).await;
    until_value(&mut ladyland, "sound", json!("drop")).await;
    // 同じ要素も、観客の要素も置き換えられる
    darknight.set("light", json!(0.1)).await.unwrap();
    until_value(&mut ladyland, "light", json!(0.1)).await;
    ladyland
        .set("presence.usr_alice.avatar", json!("spot"))
        .await
        .unwrap();

    server.shutdown().await;
}

#[tokio::test]
async fn audience_sets_only_its_own_presence() {
    let issuer = Issuer::new("k1");
    let (host, server) = start_guarded(&issuer).await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let mut alice = join_as(&server, &issuer, "audience", "usr_alice").await;
    let mut bob = join_as(&server, &issuer, "audience", "gst_bob").await;

    // ステージの変動は feed で届く
    field.set("light", json!(1)).await.unwrap();
    until_value(&mut alice, "light", json!(1)).await;
    until_value(&mut bob, "light", json!(1)).await;

    // 自分の要素は確定して、全員に届く
    let own = "presence.usr_alice.avatar";
    alice.set(own, json!("cat")).await.unwrap();
    until_value(&mut bob, own, json!("cat")).await;
    bob.set("presence.gst_bob.avatar", json!("dog"))
        .await
        .unwrap();

    // ほかは断られ、正本は変わらない
    let before = field.status().await.unwrap().snapshot.slots;
    for slot in ["light", "new", "presence", "presence.usr_alice"] {
        assert_forbidden(&alice, slot).await;
    }
    assert_forbidden(&alice, "presence.gst_bob.avatar").await;
    assert_forbidden(&bob, own).await;
    // 空の要素名は、役より先に形で断る
    assert_eq!(
        alice.set("", json!(1)).await,
        Err(SyncError::Refused("bad_request".into()))
    );
    assert_eq!(field.status().await.unwrap().snapshot.slots, before);
    // 断られても、入ったまま
    alice.set(own, json!("fox")).await.unwrap();

    server.shutdown().await;
}

/// 中継は Performer の資格で上流に入っているので、下流の観客を止められるのは中継の入口だけ
#[tokio::test]
async fn relay_does_not_lend_its_role_to_the_audience() {
    let issuer = Issuer::new("k1");
    let (host, origin_server) = start_guarded(&issuer).await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let upstream = join_as(&origin_server, &issuer, "performer", "svc_relay").await;
    let relay_host = Arc::new(Host::new());
    relay_host.relay(upstream).unwrap();
    let relay_server = FieldServer::start_with_auth(relay_host, "[::1]:0", policy(&issuer))
        .await
        .unwrap();

    // 中継も、トークンなしでは入れない
    assert_eq!(
        refused_reason(&relay_server, &mako_studio()).await,
        "unauthorized"
    );
    let alice = join_as(&relay_server, &issuer, "audience", "usr_alice").await;
    let mut performer = join_as(&relay_server, &issuer, "performer", "usr_mako").await;

    alice
        .set("presence.usr_alice.avatar", json!("cat"))
        .await
        .unwrap();
    performer.set("light", json!(0.5)).await.unwrap();
    until_value(&mut performer, "presence.usr_alice.avatar", json!("cat")).await;
    let before = field.status().await.unwrap().snapshot.slots;
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        ["light", "presence.usr_alice.avatar"]
    );

    assert_forbidden(&alice, "light").await;
    assert_forbidden(&alice, "presence.gst_bob.avatar").await;
    assert_eq!(field.status().await.unwrap().snapshot.slots, before);

    relay_server.shutdown().await;
    origin_server.shutdown().await;
}

// ── 観客の割り当て（クォータ）と、出ていったときの回収（F-03） ─────────

async fn assert_refused(slave: &Slave, slot: &str, value: Value, reason: &str) {
    assert_eq!(
        within("断られる", slave.set(slot, value)).await,
        Err(SyncError::Refused(reason.into())),
        "{slot}"
    );
}

/// 正本の状態（`Join` の応答と同じもの）にある、観客の要素
async fn presence_slots(field: &field::runtime::FieldHandle) -> Vec<String> {
    let slots = field.status().await.unwrap().snapshot.slots;
    slots
        .into_keys()
        .filter(|slot| slot.starts_with("presence."))
        .collect()
}

async fn until_presence(field: &field::runtime::FieldHandle, expected: &[&str]) {
    within(&format!("観客の要素が {expected:?} になる"), async {
        while presence_slots(field).await != expected {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

/// 監査 F-03 の条件 A: buffa の形で、JSON でない 5 MiB を頼む
#[tokio::test]
async fn audience_binary_payload_is_refused_and_joins_survive() {
    let issuer = Issuer::new("k1");
    let (host, server) = start_guarded(&issuer).await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();

    let client = unison::ProtocolClient::insecure_localhost().unwrap();
    let feed = FeedAcceptor::register(&client, FEED).await;
    within("つなぐ", client.connect(&server.local_addr().to_string()))
        .await
        .unwrap();
    let channel = within("開く", client.open_channel(PRESENCE)).await.unwrap();
    let request = JoinRequest {
        owner: "mako".into(),
        name: "studio".into(),
        join_token: Some(issuer.admit(STUDIO, "audience", "gst_eve")),
    };
    let joined: JoinReply = within("入る", channel.request(JOIN, &request))
        .await
        .unwrap();
    assert!(matches!(joined, JoinReply::Joined(_)), "{joined:?}");
    let _feed = feed.wait(PATIENCE).await.expect("feed が開かれない");

    for (payload, reason) in [
        (vec![0xff; 5 * 1024 * 1024], "quota_exceeded"),
        (RAW.to_vec(), "bad_request"),
        // 詰め直すと膨らむ JSON（`1e15` → `1000000000000000.0`）
        (
            format!("[{}1]", "1e15,".repeat(3000)).into_bytes(),
            "quota_exceeded",
        ),
    ] {
        let request = SetRequest::from_bytes("presence.gst_eve.bin", payload);
        let wire =
            <SetRequest as unison::codec::Encodable<unison::codec::ProtoCodec>>::encode(&request)
                .unwrap();
        let reply: SetReply = within("頼む", channel.request(SET, &ProtoSet(wire)))
            .await
            .unwrap();
        assert!(
            matches!(&reply, SetReply::Refused { error } if error == reason),
            "{reason}"
        );
    }
    assert!(field.status().await.unwrap().snapshot.slots.is_empty());

    join_as(&server, &issuer, "performer", "usr_mako").await;
    join_as(&server, &issuer, "audience", "usr_alice").await;
    let _ = client.disconnect().await;
    server.shutdown().await;
}

#[tokio::test]
async fn audience_quota_limits_size_name_and_count() {
    let issuer = Issuer::new("k1");
    let (host, server) = start_guarded(&issuer).await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let alice = join_as(&server, &issuer, "audience", "usr_alice").await;
    let second_tab = join_as(&server, &issuer, "audience", "usr_alice").await;

    let big = json!("x".repeat(16 * 1024));
    assert_refused(
        &alice,
        "presence.usr_alice.big",
        big.clone(),
        "quota_exceeded",
    )
    .await;
    let long = format!("presence.usr_alice.{}", "n".repeat(128));
    assert_refused(&alice, &long, json!(1), "bad_request").await;

    for i in 0..16 {
        alice
            .set(&format!("presence.usr_alice.{i}"), json!(i))
            .await
            .unwrap();
    }
    // 数は sub ごと。別のタブからでも超えられない
    for tab in [&alice, &second_tab] {
        assert_refused(tab, "presence.usr_alice.more", json!(1), "quota_exceeded").await;
        // 今ある要素の上書きは通る
        tab.set("presence.usr_alice.0", json!("again"))
            .await
            .unwrap();
    }
    // 自分で空（null）にすれば、その分だけ新しく置ける
    alice
        .set("presence.usr_alice.1", json!(null))
        .await
        .unwrap();
    alice
        .set("presence.usr_alice.more", json!(1))
        .await
        .unwrap();
    assert_eq!(presence_slots(&field).await.len(), 16);

    // 演者は縛られない
    let mako = join_as(&server, &issuer, "performer", "usr_mako").await;
    mako.set("sound.wave", big.clone()).await.unwrap();
    mako.set("presence.usr_alice.seat", big).await.unwrap();

    server.shutdown().await;
}

/// 入れ子の深い値は、`Join` の応答の中で serde_json の読める深さ（128）を超え、入る側が読めなくなる
#[tokio::test]
async fn deeply_nested_audience_value_never_blocks_joins() {
    let issuer = Issuer::new("k1");
    let (host, server) = start_guarded(&issuer).await;
    host.create(mako_studio(), Place::Local, 1).unwrap();
    let eve = join_as(&server, &issuer, "audience", "gst_eve").await;
    let nested = |depth: usize| (0..depth).fold(json!(1), |inner, _| json!([inner]));

    for depth in [126, 125, 33] {
        let slot = format!("presence.gst_eve.{depth}");
        let set = within("頼む", eve.set(&slot, nested(depth))).await;
        join_as(&server, &issuer, "performer", "usr_mako").await;
        assert_eq!(
            set,
            Err(SyncError::Refused("bad_request".into())),
            "{depth}"
        );
    }
    eve.set("presence.gst_eve.ok", nested(32)).await.unwrap();
    join_as(&server, &issuer, "performer", "usr_mako").await;

    server.shutdown().await;
}

/// 監査 F-03 の条件 B を大勢でやっても、`Join` の応答は 1 フレームに収まり続ける
#[tokio::test]
async fn crowd_filling_the_budget_never_blocks_joins() {
    let issuer = Issuer::new("k1");
    let (host, server) = start_guarded(&issuer).await;
    host.create(mako_studio(), Place::Local, 1).unwrap();
    let value = json!("x".repeat(16 * 1024 - 2));

    let mut crowd = Vec::new();
    let mut refused = 0;
    for person in 0..40 {
        let sub = format!("gst_{person}");
        let guest = join_as(&server, &issuer, "audience", &sub).await;
        for i in 0..16 {
            match guest
                .set(&format!("presence.{sub}.{i}"), value.clone())
                .await
            {
                Ok(_) => {}
                Err(error) => {
                    assert_eq!(error, SyncError::Refused("quota_exceeded".into()));
                    refused += 1;
                    break;
                }
            }
        }
        crowd.push(guest);
    }
    assert!(refused > 0, "全体の上限に届いていない");
    join_as(&server, &issuer, "performer", "usr_mako").await;
    join_as(&server, &issuer, "audience", "usr_alice").await;

    server.shutdown().await;
}

#[tokio::test]
async fn last_session_leaving_reclaims_its_presence() {
    let issuer = Issuer::new("k1");
    let (host, server) = start_guarded(&issuer).await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let mut mako = join_as(&server, &issuer, "performer", "usr_mako").await;
    let bob = join_as(&server, &issuer, "audience", "gst_bob").await;
    let first = join_as(&server, &issuer, "audience", "usr_alice").await;
    let second = join_as(&server, &issuer, "audience", "usr_alice").await;

    mako.set("sound.pulse", json!(1)).await.unwrap();
    bob.set("presence.gst_bob.pos", json!(1)).await.unwrap();
    first.set("presence.usr_alice.a", json!(1)).await.unwrap();
    second.set("presence.usr_alice.b", json!(1)).await.unwrap();
    until_value(&mut mako, "presence.usr_alice.b", json!(1)).await;

    // 同じ人のもう 1 つのタブが残っている間は、残る
    first.leave().await;
    until_visitors(&field, 3).await;
    assert_eq!(presence_slots(&field).await.len(), 3);

    second.leave().await;
    until_presence(&field, &["presence.gst_bob.pos"]).await;
    // 入っている人には、空（null）になった変動が届く
    until_value(&mut mako, "presence.usr_alice.a", json!(null)).await;
    until_value(&mut mako, "presence.usr_alice.b", json!(null)).await;
    assert_eq!(
        field.status().await.unwrap().snapshot.slots["sound.pulse"],
        state(1, json!(1))
    );

    // 後から入った人の状態には、鍵ごと無い。戻ってきた人の変動は、新しい rev で全員に届く
    let mut late = join_as(&server, &issuer, "audience", "usr_late").await;
    assert_eq!(late.get("presence.usr_alice.a"), None);
    let back = join_as(&server, &issuer, "audience", "usr_alice").await;
    back.set("presence.usr_alice.a", json!(2)).await.unwrap();
    until_value(&mut late, "presence.usr_alice.a", json!(2)).await;
    until_value(&mut mako, "presence.usr_alice.a", json!(2)).await;

    server.shutdown().await;
}

/// 上流からは下流の観客が見えないので、割り当ても回収も中継の入口が受け持つ
#[tokio::test]
async fn relay_enforces_quota_and_reclaims_upstream() {
    let issuer = Issuer::new("k1");
    let (host, origin_server) = start_guarded(&issuer).await;
    let field = host.create(mako_studio(), Place::Local, 1).unwrap();
    let upstream = join_as(&origin_server, &issuer, "performer", "svc_relay").await;
    let relay_host = Arc::new(Host::new());
    let relay = relay_host.relay(upstream).unwrap();
    let relay_server = FieldServer::start_with_auth(relay_host, "[::1]:0", policy(&issuer))
        .await
        .unwrap();

    let first = join_as(&relay_server, &issuer, "audience", "usr_alice").await;
    let second = join_as(&relay_server, &issuer, "audience", "usr_alice").await;
    let bob = join_as(&relay_server, &issuer, "audience", "gst_bob").await;
    let performer = join_as(&relay_server, &issuer, "performer", "usr_mako").await;
    performer.set("vision.cue", json!(1)).await.unwrap();

    let big = json!("x".repeat(16 * 1024));
    assert_refused(&first, "presence.usr_alice.big", big, "quota_exceeded").await;
    for i in 0..16 {
        let tab = if i % 2 == 0 { &first } else { &second };
        tab.set(&format!("presence.usr_alice.{i}"), json!(i))
            .await
            .unwrap();
    }
    assert_refused(
        &first,
        "presence.usr_alice.more",
        json!(1),
        "quota_exceeded",
    )
    .await;
    bob.set("presence.gst_bob.pos", json!(1)).await.unwrap();
    assert_eq!(presence_slots(&field).await.len(), 17);

    first.leave().await;
    second.set("presence.usr_alice.0", json!(9)).await.unwrap();
    assert_eq!(presence_slots(&field).await.len(), 17);
    second.leave().await;
    until_presence(&field, &["presence.gst_bob.pos"]).await;
    let late = join_as(&relay_server, &issuer, "audience", "usr_late").await;
    assert_eq!(late.get("presence.usr_alice.0"), None);

    // すぐ戻ってきた人の新しい値を、前の回収が消すことはない
    for round in 0..20 {
        let back = join_as(&relay_server, &issuer, "audience", "usr_alice").await;
        back.set("presence.usr_alice.0", json!(round))
            .await
            .unwrap();
        let again = join_as(&relay_server, &issuer, "audience", "usr_alice").await;
        assert_eq!(
            field.status().await.unwrap().snapshot.slots["presence.usr_alice.0"].value(),
            json!(round)
        );
        drop((back, again));
    }
    until_presence(&field, &["presence.gst_bob.pos"]).await;

    // 中継が止まるときは、下流の観客の要素を片付けてから上流を離れる
    within("中継を止める", relay.stop()).await;
    until_presence(&field, &[]).await;
    assert_eq!(
        field.status().await.unwrap().snapshot.slots["vision.cue"],
        state(1, json!(1))
    );

    relay_server.shutdown().await;
    origin_server.shutdown().await;
}
