# CC-DESIGN-001 — field プログラム

- 状態: 実装済み（2026-11-22、U1 の範囲）。正本と写し（Origin と Slave）の自動同期に作り替えた（2026-11-23）。
  QUIC で下流を待ち受ける中継（`field relay`）を足した（2026-11-23）。
  汎用の同期の層（同期のコア・QUIC の運び方・中継）を club-unison の `unison::sync` へ移し、field はそれを使う形にした（2026-11-23）。
  crates.io の club-unison 2.4（2.4.1）に追随し、要素の値の正本をバイト列（`bytes::Bytes`）にした（2026-11-24）。
  club-unison 2.5（2.5.0、ECDSA P-384 + 耐量子ハイブリッド鍵交換 X25519MLKEM768）へ更新した（2026-12-05）。
  正規のアドレス `#<name>` / `@<owner>#<name>`、既定の待ち受け `[::1]:7879`、1 プロセスで複数の field、
  SIGTERM で止まる常駐（launchd）を足した（2026-12-19、D13 の改め・D29〜D32）。
  Compose 風の常駐のライフサイクル（`field up -d` / `ps` / `down` / `remove`）と VP Chains（`field:up` / `field:ps` /
  `field:down` / `field:remove`）を足した（2026-12-20、D33〜D37）。
  presence の `List`（入口が置いている field の一覧）、入る側の自動解決、`field up` の既定を `#hq` にした（2026-12-22、D38〜D40）
  アドレスの記号を `#` から `~` に改めた（`~<name>` / `@<owner>~<name>`、2026-12-26、D29 の改め。これより前の日付の記録と
  裁定の原文にある `#` は、当時の記法のまま残す）
  入場の認可（EdDSA の `join_token` を JWKS で確かめる）、ロール（`performer` / `audience`）、認可があるときの loopback の外での
  待ち受けを足した（2026-12-26、D41〜D46、D11・D26 の改め）
  観客の要素の割り当て（クォータ）と、出ていったときの片付けを足した（2026-12-29、D47〜D50。セキュリティ監査の F-03）
- 仕様: [`docs/spec/01-field.md`](../spec/01-field.md)
- モデル: 配達 [`docs/model/field.qnt`](../model/field.qnt) ／ 認可とロール [`docs/model/auth.qnt`](../model/auth.qnt)
- コード: このレポ（`src/`、`schemas/`、`tests/`）

## 何を作ったか

ユーザが、コマンド 1 つで手元に自分の field を持ち、入った人の手元に field の写し（Slave）ができて、
field が自動で同期するプログラム。

```bash
cargo run -- up                                   # 手元の field `~hq` を [::1]:7879 で持つ（引数なしで動く）
cargo run -- up    --field '~studio' --set light=0.5
cargo run -- watch                                # 入って、手元の Slave の変動を見る（つなぐ先に一覧を聞き、1 つならそれ。D39）
cargo run -- set   light 0.8                      # 入って、置き換えを頼む（同上）
cargo run -- watch --field '@mako~studio'         # 持ち主付きの field を指す
cargo run -- up    --field '~studio' --field '@anycreative~anycreative-hq'   # 1 プロセスで複数の field
```

field は `--field <TARGET>` で指す。`<TARGET>` は正規のアドレス `~<name>`（手元の field。持ち主は空）か
`@<owner>~<name>`（D29）。旧い `--owner <owner> --name <name>` もそのまま使える（D30）。
省いたとき、`up` は `~hq` を動かし（D38）、入る側の `watch` / `set` / `relay` / `ps` はつなぐ先に一覧（`List`）を聞いて決める
（1 つならそれ。無い・複数なら一覧を添えて断る。`ps` は全部を表示する。D39、D40）。

`field up` の標準入力に `<要素> <値>`（例: `camera wide`）を打つと、持ち主として直接置き換えられる。
field が複数のときは `<TARGET> <要素> <値>`（例: `~studio camera wide`）、`--set` は `"<TARGET> <要素>=<値>"`（D31）。
値は JSON として読み、読めなければ文字列として扱う。
標準入力が閉じても（`< /dev/null`）終わらず、Ctrl-C（SIGINT）か SIGTERM で field を止めてから終わる（D32）。

常駐（Compose 風。macOS の launchd のユーザー LaunchAgent。D33〜D37）:

```bash
cargo run --release -- up -d                      # ~hq を [::1]:7879 で常駐させ、入れるのを確かめてすぐ返る
field ps                                          # LaunchAgent・pid・退避した実行ファイル・ログ・置いてある field に QUIC で入れるか（止まっていても exit 0）
field down                                        # 止めて LaunchAgent を外す（退避した実行ファイルとログは残す）
field up -d                                       # 退避した実行ファイルでビルドなしに起きる（0.3 秒ほど）
field remove                                      # （rm）止めて、LaunchAgent・退避した実行ファイル・ログを消す
```

`up -d` は `up` と同じ引数（`--field` / `--owner` / `--name` / `--place` / `--listen` / `--set`）を取り、
同じように確かめてから常駐させる。VP からは `.vp.kdl` の Chains `field:up` / `field:ps` / `field:down` / `field:remove`（slot `club-field`）で
同じことができる。

中継（`Origin ──QUIC──▶ Relay ──QUIC──▶ Slave`）:

```bash
cargo run -- relay --listen '[::1]:7881'                                                   # 上流のただ 1 つの field に入り、下流を待ち受ける
cargo run -- relay --field '@mako~studio' --listen '[::1]:7881'                            # 上流に field が複数なら --field で選ぶ
cargo run -- relay --field '@mako~studio' --connect '[::1]:7881' --listen '[::1]:7882'     # 中継の先にさらに中継（何段でも）
cargo run -- watch --field '@mako~studio' --connect '[::1]:7882'                           # 中継を通して入る
cargo run -- set   --field '@mako~studio' --connect '[::1]:7882' light 0.8                 # 中継を経て Origin で確定する
```

`watch` / `set` / `relay` のつなぐ先は、field でも中継でもよい（同じ受け答えをする）。
中継は、上流が止まると「上流が止まった」と出して下流を外し、終わる。Ctrl-C か SIGTERM なら上流から出ていき、下流を外して終わる。

| 入っている | 入っていない |
|---|---|
| 持つ（起動する） | 何を置くか（要素の種類と中身の形） |
| 入る / 出ていく | 描画するクライアント |
| 要素を置き換える（持ち主が直接 / 入った人が頼む） | 住所 |
| 入場の認可（`join_token`）とロール（演者 / 観客）。認可があれば外からも入れる | Hub からの公開鍵の自動の取り直し、CLI から loopback の外へつなぐこと |
| 手元の Slave が自動で同期する | クラウドの置き場 |
| 中継（Slave を下流の Slave の配り手にする。同じプロセスの中） | どの中継に入るかの案内、つなぎ替え |
| QUIC で下流を待ち受ける中継のプロセス（`field relay`。何段でも） | |
| 止まる / 立ち上がり直す | |
| 常駐させる・様子を見る・止める・片付ける（`up -d` / `ps` / `down` / `remove`。macOS） | ほかの OS の常駐（systemd など） |

## 構造

```
┌─ field プログラム（1 プロセス）───────────────────────────────────┐
│  main      引数を読む。up / relay / watch / set / ps / down / remove │
│  daemon    常駐のライフサイクル（up -d / ps / down / remove）         │
│  service   常駐の置き場・plist・launchctl（macOS の動作だけ cfg）    │
│  host      field と中継の入れ物。鍵（持ち主 + 名前）で引く            │
│  runtime   1 field = 1 タスク。入る・出ていく・置き換える・止まる       │
│  relay     中継（unison の Relay）に、上流の field の名札を付ける       │
│  core      field そのもの。名札と、入っている人。IO なし               │
│  auth      join_token の検証（JWKS）とロール。IO なし（ファイルを読む入口だけ） │
│  protocol  入口。KDL のスキーマ。Join に名札を載せ、残りは unison の部品 │
│  client    入って、手元に Slave を持つ（unison の ConnectedSlave）      │
└───────────────────────────────────────────────────────────────┘
         │ 使う
┌─ club-unison（unison::sync。field では field::sync の名で見える）─────┐
│  同期のコア  Slots・Origin・Subscription・Slave・Inlet・Upstream・Source │
│  中継        Relay・RelayPresence                                  │
│  運び方      配る側: FeedSource・spawn_feed・parse_set_request・      │
│              into_set_reply・SetRequest / SetReply・JOIN / SET / UPDATE │
│              入る側: FeedAcceptor・ConnectedSlave・JoinError          │
└───────────────────────────────────────────────────────────────┘
         ▲ QUIC（club-unison。presence は入る人が、feed は field が開く stream）
```

| 部品 | ファイル | 役割 | IO |
|---|---|---|---|
| sync | club-unison の `unison::sync`（`src/lib.rs` で `pub use unison::sync;`） | 要素ごとの `(rev, payload)`。Origin・Slave・購読・中継・QUIC の運び方の部品 | 運び方の部品がネットワークを使う |
| core | `src/core.rs` | field の名札・入っている人・動いているか。要素は中の Origin | なし |
| runtime | `src/runtime.rs` | field を 1 タスクで動かす | なし |
| relay | `src/relay.rs` | 中継（`unison::sync::Relay`）に上流の field の名札を付け、`Host` で鍵から引けるようにする | なし（預かった写しの上流への口が、ネットワークを使う） |
| host | `src/host.rs` | field と中継の入れ物 | なし |
| quota | `src/quota.rs` | 観客の要素の上限と、片付けの台帳（D47〜D50） | なし |
| auth | `src/auth.rs` | `join_token` の検証（`JwksStore`）、ロール（`Role::can_set`）、入口の決まり（`AuthPolicy`） | なし（`JwksStore::from_file` だけファイル） |
| protocol | `src/protocol.rs`、`schemas/field.kdl` | `List`（置いているものの鍵の一覧）、`Join`（名札で入る先を引き、名札の付いた状態を返す）。`Set` と `Update` は unison の部品で受け答えする。field にも中継にも同じ道で入れる | ネットワーク |
| client | `src/client.rs` | 名札で入り、手元に `ConnectedSlave` を持つクライアント | ネットワーク |
| main | `src/main.rs` | `field up` / `field relay` / `field watch` / `field set` / `field ps` / `field down` / `field remove` | 引数、端末 |
| daemon | `src/daemon.rs`（bin） | 常駐のライフサイクル。引数を確かめ、launchd を呼び、QUIC で入れるか確かめて表示する。launchd の無い OS では `up -d` / `down` / `remove` を断り、`ps` は QUIC だけを見る | launchd、ネットワーク、ファイル |
| service | `src/service.rs` | 置き場の導出（ラベル・`CLUB_FIELD_SERVICE_HOME`）、試験用ラベルの隔離、plist（XML1）、`ProgramArguments`、`launchctl print` の読み取り、実行ファイルの退避（どの OS でも）。`service::launchd`（macOS だけ）が `launchctl` / `plutil` を呼ぶ | 退避と `launchd` だけファイル・プロセス |

`sync`（`unison::sync`）は field の語彙（持ち主・名前・場所・`FieldKey`）を一切使わない。field の側から `sync` を使い、
`sync` から field の側は使わない。field の中では、これまでどおり `crate::sync` / `field::sync` の名で見える。

## 決めたこと

| # | 決めたこと | 内容 | 理由 |
|---|---|---|---|
| D1 | 言語と通信 | Rust + tokio + club-unison | Field サーバは Rust（2026-08-14 の mako の指定）。unison はこのために作った道具 |
| D2 | コードの置き場 | `chronista-club/club-field`（このレポ） | ポータル（Web）とは道具も出し方も別なので、レポを分けた |
| D3 | 名前 | crate `club-field`、コマンド `field` | `club-unison` / `club-kdl` と揃える。Ladyland の `fieldd` とぶつからない |
| D4 | プロセスと field | 1 プロセスが複数の field を持てる（1 field = 1 タスク）。`field up` は `--field` の数だけ動かす（既定は 1 つ。D31） | 手元とクラウドで同じプログラムにする |
| D5 | 変動の道のり | 順番どおり・新しいものだけ・応答の道あり・受け取る側で捨てる（モデルの `streamLatestMerge`） | モデルで、常に今の状態（どの道でも破れる）以外が全部成り立つ。応答の道を足しても合流する |
| D6 | 「新しいものだけ」の作り | 購読（`sync::Subscription`）が、変わった要素の索引と、`tokio::sync::watch` の知らせ（通し番号だけ）から、前回より後に変わった要素の今の値を引く | 購読者ごとの待ち行列が無い。溜まるのは要素の数まで。古いものは stream に書き込む前に畳まれる |
| D7 | 知らせに載せるもの | 要素 1 つぶんの `(life, slot, rev, payload)`。値は丸ごと | 間引いても追いつける。前の代を捨てられる |
| D8 | 代の決め方 | 起動した時刻（ミリ秒） | 保存なしで、立ち上がり直すたびに必ず大きくなる |
| D9 | 同期の契機 | 要素が置き換えられたときだけ（変動駆動）。時計（tick）はやめた | 裁定 13。変わっていないものを送り続けない |
| D10 | 持ち主 | `--field @<owner>~<name>`（または旧い `--owner`）で名乗る。確かめない。省けば持ち主は空（手元の field） | 手元専用の段階 |
| D11 | 待ち受け先 | 認可が無ければ loopback だけ。それ以外を指定すると起動しない（2026-12-26 に、認可があれば外でもよいと改めた。D44） | 認可なしで外に開かない |
| D12 | 保存 | しない | spec のとおり |
| D13 | ポート番号 | 既定は `[::1]:7879`（`field up` の待ち受け、`watch` / `set` / `relay` のつなぐ先） | Ladyland の既定（PR #93）と `lnx-server.toml` に揃える。前の仮置き `[::1]:7880` は floor-burst とぶつかった（2026-12-19 に改めた） |
| D14 | 道を 2 本に分ける | `presence`（入る人が開く。`Join` / `Set`）と `feed`（field が開く。`Update`） | 入る人が開く channel の event は、受け取る側の待ち行列（256 件）が満ちると黙って捨てられる（club-unison の `UnisonChannel`）。field が開く stream は受け取る側が直接読むので、取りこぼさず、遅ければ QUIC の流量制御が送る側を待たせる |
| D15 | Slave の合流の決まり | 同じ代で、手元より新しい rev だけを受け入れる（`Slots::merge`） | 道がいくつあっても（応答、要素ごとの stream、中継）合流する。モデルの反例 2・4・5 を防ぐ |
| D16 | 頼んだ人は応答でも合流させる | `Slave::set` は、確定した変動を応答で受け取り、手元にも合流させてから返る | 頼んだ側は、`set` が返った時点で確定した値を持つ（知らせを待たない）。知らせと順番が入れ替わっても D15 で戻らない |
| D17 | 同期を汎用の部品に分ける | club-unison の `unison::sync`（PR #138 で入り、PR #139 で値の正本が `Bytes`、wire が `buffa` になった。crates.io の 2.4）。field の語彙を使わない。field の側には残さない（`src/sync.rs` は消し、`pub use unison::sync;` の 1 行にした） | 裁定 13。field で先に作って確かめた `src/sync.rs` と運び方・中継を、club-unison の側へそのまま移した。同じものを 2 か所に持たない |
| D18 | 値の形 | 正本はバイト列（`bytes::Bytes`。`SlotState` / `SlotUpdate` / `SetRequest` の `payload`）。`core::Field` / `FieldHandle` の `set_bytes` は中身を問わず、写さずに正本にする（同じプロセスの中の受け渡しは写さない）。`feed`（buffa）は値の中身を変えずに運ぶ（送る側・受ける側でそれぞれ写す）。JSON の値で置き換える `set` は、詰めた JSON のバイト列にして `set_bytes` を通る便利な入口。ただし presence（`Join` の応答、`Set` の頼みと応答。QUIC の中継が上流へ頼みを運ぶ道も）は JSON の道なので、**field の値は当面 `set` が作る形（詰めた JSON）に限る**。この形なら、どの道を通っても同じ rev で同じバイト列になる。`set_bytes` で JSON でない値や詰めていない JSON を入れると、presence を通った写しとは同じ rev でバイト列が違う（モデルの `sameRevSameValue` がバイト単位で崩れる） | 中身の形（U2）がまだ決まっていない。unison の `unison::sync` の正本が `Bytes` になり（2.4）、protobuf（`buffa`）も JSON も同じ要素の上で扱えるようになった。field の中はそれに合わせる。presence を buffa にすれば端から端まで protobuf を通せるが、`Join` の中身（名札）と `schemas/field.kdl` が変わるので、この追随には入れない（下の「実装して分かったこと」「この先」） |
| D19 | 要素の名前 | 空でなければ自由。空は断る（`bad_request`） | 中身の形と一緒に決める |
| D20 | 中継の形 | `Origin` も `Slave` も `Source`（購読と、頼みの行き先）になる。`Slave::follow(&source)` で下流の Slave を作る | Slave も Origin と同じ形の状態を持つので、配り方も同じでよい。rev は Origin が振ったまま運ぶ |
| D21 | 同時に出す頼みの数 | 1 つの Slave（presence 1 本）から同時に出す `Set` は 128 まで。超えたぶんは手元で待つ | field の側は presence の request を待ち行列（256 件）から 1 つずつ処理し、満ちると黙って捨てる（下の「実装して分かったこと」）。中継が下流の頼みをまとめて運ぶと、すぐ満ちる |
| D22 | QUIC の中継の置き方 | 上流に入った `FieldSlave` を `Host::relay` で預け、field と並べて置く（`Hosted::Field` / `Hosted::Relay`）。鍵は上流の名札（持ち主 + 名前）。protocol は、どちらにも同じ道（presence / feed）・同じ受け答えで入れる | 下流から見て field と区別が要らない（`watch` / `set` / 次の中継がそのまま使える）。`host.create` と同じ手触り。sync を field の語彙で汚さない（中継が使うのは `Source::subscribe` / `Source::upstream` だけ） |
| D23 | 中継が下流の頼みを運ぶ順番 | presence 1 本ごとに別のタスクで応対し、1 本の中では届いた順に 1 つずつ上流へ運ぶ。運ぶ間、lock は握らない | ある下流の頼みが上流の返事を待っていても、ほかの下流の `Join` / `Set` は待たされない。1 人の頼みの順番は保たれる（spec の「モデルが単純化していること」の実際の列: 1 人の頼みは、その人の道で順に届く。モデル自身は頼みどうしの順番を決めていない） |
| D24 | 中継が断る頼み | 空の要素名は、上流へ運ぶ前に断る（`bad_request`）。上流が断った理由はそのまま返す。上流に届かなかった頼みは `unreachable` | 無駄に上流まで往復しない。何段重ねても、断る理由は Origin のものが届く。`unreachable` は確定したかどうか分からない（確定していれば feed で届く）ので、`stopped` と分けた。ただし、頼みの途中で中継の上流へのつながりが切れると、D25 で `stopped` が返ることがある（このときも、確定したかは分からない。直後に下流は外される） |
| D25 | 外れたら、返事を待っている頼みも終わる | `Slave::set`（`sync::Link`）は、上流の返事を待つ間に Slave が上流から外れたら、待つのをやめて `Closed` を返す。待つのは「閉じた」だけの知らせで、変動の知らせとは分ける | unison の `UnisonChannel::close` は返事待ちの request を解かず、request の時間切れ（30 秒）まで待たせる（下の「実装して分かったこと」）。中継が止まったとき、下流の頼みを抱えたタスクを残さない。変動の知らせ（`Version`）で待つと、変動のたびに返事待ちの頼みが全部起きる（下の「実装して分かったこと」） |
| D26 | `field relay` の待ち受け先 | `--listen` は必須（既定なし）。ポート 0 なら空いているポート。`--jwks` が無ければ loopback だけ（D11、D44） | 中継は上流と同じマシンで動かすことが多く、`field up` の既定（`[::1]:7879`、D13）とはぶつかる。中継の既定のポートは台帳に無いので、決めずに置く |
| D27 | club-unison の版の決め方 | crates.io の版で指定する（`club-unison = "2.5"`。`Cargo.lock` は 2.5.0） | `unison::sync` が crates.io の 2.4 に入り、2.5 で既定の証明書が ECDSA P-384、QUIC / WebTransport 鍵交換が耐量子ハイブリッド `X25519MLKEM768`（非対応 peer へ自動フォールバック）になった |
| D28 | field の入口の組み方 | `unison::sync` の既製の入口（`SyncServer` / `serve_sync_channel` / `SyncTarget`、`ConnectedSlave::join`）は使わない。presence の応対と `Join` は field が持ち、`Set` / `Update` / feed / 入った後の写しは unison の部品（`spawn_feed`・`parse_set_request`・`into_set_reply`、`FeedAcceptor`・`ConnectedSlave::attach`）で組む。道の名前（`presence` / `feed`）とスキーマ（`schemas/field.kdl`）は変えない | 既製の入口は「1 つの待ち受け = 配り手 1 つ」で、`Join` に中身が無く、応答は名札の無い状態。field は 1 つの待ち受けに複数の field と中継を置き（D4、D22）、`Join` の名札で入る先を引き、応答に名札を付ける。部品で組めば、下流から見た受け答え（結合テスト 23 件）は 1 つも変わらない（PR #4 の時点。club-unison 2.4 で、部品の `spawn_feed` が書く `Update` の wire は JSON から buffa になった。field の protocol の version は 0.1.0 のまま据え置く。まだ外に出していない） |
| D29 | field のアドレス | 正規のアドレスは `@<owner>~<name>`。持ち主を省いた `~<name>` は手元の field で、`owner` は空（`""`）。`@local` のような予約語は作らない。`FieldKey::parse` / `FromStr` で読み、`FieldKey::canonical` / `Display` で書く。全角のチルダ `〜`（U+301C）/ `～`（U+FF5E）は `~` に直してから読む。`#` が入っていれば、空・空白の次に、ほかの誤りより先に `FieldKeyError::RoomHash` で「`#` は Room の記号。field は `~<name>` か `@<owner>~<name>` の形で」と案内して断る。空・空白入り（前後も含む）・`~` が無い / 2 つ以上・名前が空・`@` の後が空・先頭の `@` が無い持ち主・持ち主や名前に余分な `@` は読まない。鍵として正しいか（名前が空でない、持ち主にも名前にも 空白 / `#` / `~`（全角も）/ `@` が無い）は `FieldKey::check` で、`Field::try_new`（`FieldError::InvalidKey`）と `Host::create`（`HostError::InvalidKey`）が作る前に確かめる。`Field::new` は正しくない鍵で panic する（鍵が正しいと分かっているとき用）。wire（`Join` の `owner` / `name`）は変えない | 2026-12-26 に記号を `#` から `~` に改めた（mako の裁定、`mem_1CiPkjSqK3g1rKMcNpmMw1`）: `#` は Chronista Hub の Room（`@<handle>#<slug>`）の記号になり、`/@<handle>~<slug>` は `~` が URL の非予約文字なので、そのまま正規の URL と field ごとの OGP になる（`#` だと後ろがフラグメントになる）。全角も読むのは、日本語入力のまま打てるように。2026-12-19 の時点では Ladyland の `ClubFieldTarget`（PR #93）と同じ `#` の文法だった（記号の移行は Ladyland 側の仕事）。Ladyland は前後の空白を落としてから読むが、field は前後の空白も断る（task の仕様のとおり。CLI の引数に前後の空白が入ることはまず無い）。正しい鍵は `parse(canonical())` で元に戻る。名前が空の field は作れないので、名前が空の `Join` は `no_such_field` で断られる |
| D30 | 旧い指定との共存 | `--field` と `--owner` / `--name` は混ぜられない（clap が断る）。`--owner` だけでは断る（`--name` が要る）。`--name` だけなら持ち主は空（`~<name>` と同じ）。どれも無ければ、`up` は `~hq`（D38）、入る側は一覧から決める（D39。2026-12-22 までは、どちらも手元の studio）。旧い指定の鍵も D29 で確かめる | `--name` だけを手元の field にすれば、`~<name>` の持ち主を省く決まりと揃う |
| D31 | 1 プロセスで複数の field | `field up --field A --field B …`。同じアドレスを 2 回は断る。field が 1 つなら標準入力 `<要素> <値>`・`--set <要素>=<値>`（前と同じ）。複数なら `<TARGET> <要素> <値>`・`--set "<TARGET> <要素>=<値>"`（アドレスに空白は入らないので、空白で切る）。頭の語がアドレスとして読めれば、field が 1 つでも `<TARGET>` として扱う（動かしていない field なら断る）。`#` か `@` で始まり `#` を含む語（旧い記法・Room のアドレス）は、D29 の案内を添えて断る。表示の行の頭に field のアドレスを付ける。止めるときは全部止めてから待ち受けをやめる | 手元で studio と別の field を 1 つの常駐で持てるようにする。1 つのときの使い勝手は変えない。いつも `<TARGET>` を付けるスクリプトが、1 つのときに `~studio` という要素を作ってしまわないよう、1 つのときも頭のアドレスを読む（moody-blues の指摘）。旧い `#studio light 0.8` を断るのも同じ理由 |
| D32 | 常駐と止め方 | Unix では Ctrl-C（SIGINT）に加えて SIGTERM でも、field を（全部）止める → 待ち受けをやめる、の順で終わり、exit 0（`field relay` / `field watch` も同じ合図）。合図の受け口は待ち受けを始める前に置く。標準入力が閉じても終わらない | launchd などは SIGTERM で止める。受け口を置く前に届いた SIGTERM は既定の動き（いきなり死ぬ）になるので、先に置く |
| D33 | 常駐のライフサイクル（Compose 風） | `field up -d`（`--detach`）で常駐させてすぐ返る。`field ps` で様子、`field down` で止めて LaunchAgent を外す、`field remove`（`rm`）でさらに退避した実行ファイルとログも消す。`-d` の無い `field up` はそのまま（フォアグラウンド）。`up -d` は `up` と同じ確かめ（`ensure_loopback`・`--field` / `--owner` / `--name`・`--set` の形）を起こす前に済ませ、`--listen` のポート 0 は断る（どこで待ち受けたか確かめられない） | ladyland / dark-night / club-field の VP Chains から、手元の `~studio` をワンショットで起こす・見る・止める・片付けるため（task `mem_1CiBSr6oMGSfgudi1JqdmZ`） |
| D34 | 常駐の形 | macOS のユーザー LaunchAgent（ラベル `club.chronista.field`、`~/Library/LaunchAgents/club.chronista.field.plist`、ログ `~/Library/Logs/club-field.log`）。`ProgramArguments` は退避した実行ファイルのフォアグラウンドの `up`（`--listen` / `--place` / `--field <正規のアドレス>…` / `--set …`。`-d` は付けない）。`RunAtLoad = true`、`KeepAlive = { SuccessfulExit = false }`（SIGTERM で exit 0 なら起こし直さず、異常に終わったときだけ起こし直す。D32）。同じラベルが載っていれば先に `bootout` して降りるのを待ち（降ろせなければ、前の plist と常駐に触れずに失敗する）、それから plist を一時ファイルに書いて `plutil -lint -s` を通し、rename で置いてから `bootstrap` する | `lnx` の `server:install`（`tasks/_lib/agent.rb`）と同じ作法。壊れた plist を置くと次のログインで止まり続ける |
| D35 | 実行ファイルの退避 | `current_exe()` を `~/.local/share/club-field/bin/field` へ写す。同じディレクトリの一時ファイル（`field.new.<pid>`）に写して 0o755 にしてから rename で差し替える（上書きしない）。`canonicalize` して同じファイルなら写さない。`down` は退避した実行ファイルとログを残し、`remove` だけが消す | `target/` はビルドのたびに変わり、mbx では symlink の先にある。macOS（ARM64）では走っている実行ファイルを上書きするとコード署名の vnode キャッシュが壊れ、次の起動が SIGKILL される。退避を残せば次の `up -d` はビルドなしで起きる |
| D36 | 起きたことの確かめ方 | `bootstrap` の後、launchd の job に pid が付き、最初の field に `FieldSlave::join` で入れて、その代（起動した時刻）が `bootstrap` の直前より後になるまで、最大 10 秒待つ（入れたら `leave`）。名札・代・待ち受け・pid・ログの置き場を出して exit 0。`bootstrap` が失敗したときも、起きないときも、job を降ろし、plist を外し、ログの最後の 20 行を添えて失敗する。`ps` は QUIC で 3 秒まで待ち、入れなければ `stopped` と出して、動いていても止まっていても exit 0 | 前から同じポートで待ち受けている別の `field up` に入って「起きた」と見誤らないよう、代で見分ける。起きないまま載せておくと、異常終了のたびに起こし直され、次のログインでも起きる。待つ長さは task の「最大 5 秒ほど」より長くした（初めて写した実行ファイルの起動は、macOS の検査で遅れることがある）。`ps` は VP の `field:ps` が赤（Failed）にならずに様子を見られるよう、常に exit 0 |
| D37 | 試すときの隔離と OS | `CLUB_FIELD_SERVICE_LABEL`（ラベル）と `CLUB_FIELD_SERVICE_HOME`（`HOME` の代わり）で差し替える。置き場の名前はラベルから（`club.chronista.field.test.42` → `club-field.test.42`）。ラベルは `club.chronista.field` か `club.chronista.field.<[A-Za-z0-9._-]>` だけ（ほかのアプリの job・plist・置き場を止めたり消したりしない）。本番のラベルのまま置き場だけを差し替えるのは、どのコマンドでも断る（launchd の job は置き場によらないので、本物の常駐に触れる）。本番以外のラベルで本番のポート 7879 か本当の `HOME` を使う `up -d` は断る。launchd の無い OS では `up -d` / `down` / `remove` を断り、`ps` は QUIC で入れるかだけを見る。計算（置き場・隔離・plist・`ProgramArguments`・`launchctl print` の読み取り・退避）はどの OS でもテストし、launchd を呼ぶ部分だけ `#[cfg(target_os = "macos")]` | 結合テストが本物の launchd に載せても、本番の常駐・置き場・ポートに触れない（`lnx` の `isolation_problems` と同じ作法）。CI は Ubuntu で回る |
| D38 | 手元で開く field の正本 | 引数なしの `field up` / `field up -d`（VP Chain `field:up`）は `~hq` を動かす（`DEFAULT_FIELD`）。どのローカル field を開くかを決めるのは club-field のここだけ | mako の裁定（`mem_1CiGQ2N7oEWaxU7eZrnL54`、「#hq 切り替えまで」）。公開・招待・ロビーは Chronista Hub が持ち、各クライアントは名前を持たない（D39）ので、名前を変えるのはここ 1 か所で済む |
| D39 | presence の `List` | 入口が置いているもの（field と中継）全部の鍵を `ListReply { fields: Vec<FieldKey> }`（`{"fields":[{"owner":"","name":"hq"}]}`）で返す。順は `FieldKey` の `Ord`（持ち主 → 名前。手元の field が先頭。`Host::all_fields`）。`joined` に触れず、入る前でも入った後でも答える。クライアントは `FieldSlave::list`（つなぐ → presence を開く → `List` → 切る。失敗しても必ず切る） | Lnx / Ladyland / DarkNight と `field watch` / `set` / `relay` / `ps` が field の名前を持たずに入れるようにする。Lnx などは同じ presence のまま `List` → `Join` と続けるので、`List` が入ることを変えてはいけない。中継も同じ入口なので、中継の下流も同じやり方で入る先を決められる |
| D40 | 入る側の決め方 | `--field`（か `--owner` / `--name`）を省いた `watch` / `set` / `relay` は、つなぐ先に `List` を聞き（3 秒まで待つ）、1 つならそれに入る。無ければ「`<connect>` に動いている field が無い」、複数なら「`<connect>` には複数の field が動いている（`~hq, @mako~live`）。`--field <TARGET>` で選んでください」で断る。`ps` は一覧の field に 1 つずつ入って全部を表示し、聞けない・返事が無い・無いときも `field: stopped` と出して exit 0（D36）。指せば、前と同じくその 1 つに入る | 黙って先頭を選ぶと、複数動いているときに違う field へ頼みを出してしまう。`List` を待つ長さを決めないと、誰も待ち受けていないとき QUIC の接続が諦めるまで（60 秒ほど）黙って待つ（`--field` で指したときの `Join` は前のまま待つ） |
| D41 | 認可の形 | `auth::JwksStore` が JWK Set（Ed25519）を持ち、`join_token`（EdDSA の JWT）を署名 → 中身の順に確かめる。決まりは spec の「入場券」。JWT の crate は足さず、club-unison が既に使っている `aws-lc-rs`（署名）と `base64` で組む。Ed25519 でない鍵・署名用でない鍵が混ざっていてよいが、使える鍵が 0・同じ `kid` が 2 つなら読み込みを断る。知らない拡張（`crit`）の付いたトークンも断る（RFC 7515）。鍵は `RwLock` で持ち、`replace_from_json` で動かしたまま差し替えられる（読めなければ前の鍵のまま） | field は DB を持たず、Hub に問い合わせずに入場を決める（task `mem_1CiPnY62M5HCX69R2WCVcY`）。差し替えは、Hub から鍵を取り直す次の段（CF3）のため |
| D42 | 入口の決まり | `AuthPolicy::OpenLocal`（`FieldServer::start`。誰でも `Performer`）か `AuthPolicy::Jwks`（`FieldServer::start_with_auth`）。`Join` で、入る先を引く前に確かめる。断る理由は `unauthorized` だけを返し、内訳（`AuthError`）は field の側のログ（WARN）に出す。入っていない相手が起こせる警告はプロセス全体で 1 秒に 1 行までにし、名乗られた鍵は置いてある field のものだけを出す。トークンはログにも `Debug` にも出さない | 前からの使い方（手元・テスト）を変えない。理由を細かく返すと、探る手がかりになる。ログを抑えるのは、外の相手が断られ続けるだけでディスクを埋められないように（moody-blues の指摘） |
| D43 | 役の検査 | `Joined` が `Role` を持ち、`Set` のたびに `Role::can_set` を見る。field でも中継でも、要素を渡す前に `forbidden` で断る。要素名の形（`bad_request`）が先 | 中継は演者として上流に入るので、上流では下流の観客を止められない（モデルの `naiveRelay`） |
| D44 | 外での待ち受け | `--jwks <PATH>` があるときだけ、loopback 以外でも待ち受ける（`field up` / `up -d` / `relay`）。JWKS は起動のときに読み、読めなければ起動しない | D11 の改め。認可なしで外に開かないのは同じ |
| D45 | トークンの渡し方 | `watch` / `set` / `ps` と `relay` の上流は `--token <JWT>`、無ければ環境変数 `CLUB_FIELD_JOIN_TOKEN`（空は無いのと同じ）。`relay` の下流への認可は `--jwks` で、上流とは別 | 引数はほかのプロセスから見えるので、環境変数でも渡せるようにする |
| D46 | 認可ありの常駐の確かめ方 | `up -d --jwks` は `--jwks` を絶対パスにして `ProgramArguments` に載せる。起きたことは `Join` ではなく `List` で確かめる（`0.0.0.0` / `[::]` は loopback に読み替えてつなぐ）。その前に、ポートを持っているのが起こした job の pid であることを `lsof` で見る。loopback でない特定のアドレス（LAN など）では、クライアントがつなげないので `lsof` だけで確かめ、その旨を表示する。`ps` は、`unauthorized` なら一覧に鍵があることを見て `running（認可あり…）`（無ければ `stopped`）、loopback でない `--connect` なら `分からない` と出す（どちらも exit 0） | 短命のトークンは常駐させる人の手元に無い。`List` には代が無いので、前からある別の field と見分けるのに D36 の方法が使えない |
| D47 | 観客の割り当て | `src/quota.rs` の `Ledger`（入口ごとの台帳。IO なし）。名前 128 バイト・値 16 KiB・JSON・1 人 16 要素に加え、入れ子 32 段、1 人 64 名（空にしたものも）と、`presence.*` 全体で 4 MiB。値は `Value` に読んで詰め直し、その後でも測る。全体を数え直すのは、新しく置くときと、256 バイト刻みで大きくなるときだけ | 1 人の上限（256 KiB）だけでは、32 人で 8 MiB に届く。詰め直しで膨らむ JSON がある（`1e15` → `1000000000000000.0`）。全体の上限はフレームの半分で、残りは演者の要素のため。serde_json が読めるのは 128 段までで、`Join` の応答では値が 3 段内側に入るので、125 段の値 1 つで入る側が応答を読めなくなる（独立レビューで見つかり、実測した） |
| D48 | 片付けは `null` | `unison::sync` に要素を消す操作が無い。`null` で置き換えて rev を進め、`FieldSnapshot::new` が `null` の観客の要素を除く（field でも中継でも `Join` の応答はここを通る） | rev を保つので、手元に古い写しを持つ Slave にも、戻ってきた人の変動が届く（消して rev 1 から始めると捨てられる）。正本には名前と `null` だけが残るので、D47 の 64 名で抑える |
| D49 | field での片付け | `Field` が観客の `VisitorId` → `sub` を持ち、`leave` の中で片付ける。観客の `Set` は `VisitorId` を添えて頼み、もう出ていった人の頼みは `not_joined` で断る | 1 つのタスクが順に受けるので、片付けた後に置かれることがない。`Presence` の drop を通るので、切断でも同じ |
| D50 | 中継での片付け | 上流から下流の観客は見えない（D43）ので、中継の入口も同じ台帳を持つ。片付けは上流への頼み。同じ `sub` の頼みと片付けは 1 つずつ運ぶ（`sub` ごとの lock）。届かなければ 1 秒おきに 3 回まで。`RelayHandle::stop` は残りを片付けてから離れる（3 秒まで待つ） | すぐ戻ってきた人の新しい値を、前の片付けが後から消さないように。ほかの人は待たせない |

D1〜D5 は mako の承認（2026-11-22「ok」）。D6〜D13 は claude の案で、同じ承認のもとで進めた。
D5〜D7 の見直し、D9、D14〜D21 は、2026-11-23 の mako の裁定（GO、「あとはrecommendでOK」）のもとで claude が決めた。
D22〜D26 は、2026-11-23 の mako の裁定（「`field relay` を先に小さく通してから `club-unison` へ輸出」）を受けて
lead から渡された task（`mem_1ChKHwzGspREaztdkR7CDP`）のもとで claude が決めた。
D17 の改め、D27、D28 は、club-unison への輸出（`mem_1ChKdJTLL17QHAFpktCt6S`）を受けて lead から渡された task
（`mem_1ChKfmFQhwDDA2TEvfuUUG`）のもとで claude が決めた。
D17・D18・D27 の 2 度めの改め（club-unison 2.4 への追随）は、lead から渡された task（`mem_1ChLc7zqUyoDBGkF8b98Kc`）の
もとで claude が決めた。D18 の「presence は JSON のまま、値は当面 JSON に限る」は lead に共有した。
D13 の改め、D29〜D32 は、club-field 一本化（Epic `mem_1Ci8fi2Qxccmv5pxCt61hn`）の Phase 1 / Step 2 として
lead から渡された task（`mem_1Ci8fowoJvu6nbnYeQEWWY`）の仕様（アドレスの文法、既定のポート、`--field`、SIGTERM）に沿って、
細部（D30 の `--name` だけの扱い、D31 の複数のときの入力の形）を claude が決めた。
D33〜D37 は、同じ Epic の task（`mem_1CiBSr6oMGSfgudi1JqdmZ`、依頼元 ladyland）の確定仕様に沿って、
細部（ポート 0 を断る、代で起きたことを見分ける、起きなければ降ろして plist を外す、待つ長さ、置き場の名前の導出、ラベルの名前空間）を claude が決めた。ラベルの名前空間・本番のラベルでの置き場の差し替えを断ること・降ろしてから plist を差し替える順は moody-blues の指摘。
D38〜D40 は、mako の裁定（`mem_1CiGQ2N7oEWaxU7eZrnL54`）を受けて lead から渡された task（依頼元 lnx）の仕様
（`List` の形と順、`List` が `joined` を変えないこと、`#hq`、0 / 1 / 複数のときの振る舞い）に沿って、
細部（`List` を待つ長さ 3 秒、`ps` の表示の順と失敗の出し方）を claude が決めた。

D29 の改め（`#` → `~`）は、mako の裁定（2026-12-26、`mem_1CiPkjSqK3g1rKMcNpmMw1`）を受けて lead から渡された task
（`mem_1CiPnXxb7TUmHMoHjiG175`）の仕様に沿った。細部（D31 の、標準入力と `--set` の頭にある旧い記法を断ること、
シェルでの引用符の案内）は claude が決めた。

D41〜D46 は、mako の裁定（2026-12-26、同上）を受けて lead から渡された task（`mem_1CiPnY62M5HCX69R2WCVcY`）の仕様に沿った。
細部（`crit` と重なった `kid` を断ること、`Debug` にトークンを出さないこと、D46 の `lsof` と、loopback でないアドレスの扱い）は claude が決めた。

D47〜D50 は、セキュリティ監査（`mem_1CiU6wpZh44aDWwa29vh1c`）の F-03 を受けて lead から渡された task（`mem_1CiUUGvcZG9h8iWxrzUpee`）の仕様
（128 バイト・16 KiB・JSON・16 要素・最後のセッションでの片付け）に沿った。細部（64 名、入れ子の 32 段、全体の 4 MiB、`null` での片付け、中継の順番と止まるときの片付け）は claude が決めた。

D2 と D3 は、当初 `chronista.club` レポの `field/` に置く案で承認され、そのとおり実装した。
その後「ポータルとサーバが同居している」ことから、マージ前に別レポへ移すと mako が決め、
名前は `club-field` になった（2026-11-22）。外に公開する名前は `club-` で揃える、という
chronista-club の決まり（2026-05-15）に合わせている。

### 前の版（tick）から変えた点

| 点 | 前 | いま | 理由 |
|---|---|---|---|
| field の中身 | 時計（tick）だけ | 名前の付いた要素の集まり。要素ごとに `(rev, value)` | 裁定 13 |
| 送る契機 | 一定間隔（`--tick-ms`） | 要素が置き換えられたとき | 裁定 13 |
| 入った人の手元 | 届いた `Tick` を 1 件ずつ読む（`FieldClient::next_tick`） | 手元の Slave を読む。Slave は裏で自動同期する | 裁定 9 |
| 入った人からの更新 | 無い | `Set` で頼み、Origin が確定する | 裁定 11 |
| 道 | `presence` 1 本（`Tick` は presence の event） | `presence` と `feed` の 2 本 | D14 |

## 流れるデータ

スキーマの正本は [`schemas/field.kdl`](../../schemas/field.kdl)。

| 操作 | 道 | 向き | 中身 |
|---|---|---|---|
| `List`（request） | presence | 入る人 → 入口 | 無し（`{}`）。入る前でも入った後でも答え、入っていることを変えない（D39） |
| `List` の応答 | presence | 入口 → 入る人 | `{"fields": [{"owner": "", "name": "hq"}, …]}`。置いているもの（field と中継）全部の鍵（`Vec<FieldKey>`）、持ち主 → 名前の順 |
| `Join`（request） | presence | 入る人 → field | `owner`、`name`、`join_token`（認可のある入口だけ。無ければ JSON に現れない。D41） |
| `Join` の応答 | presence | field → 入る人 | その時点の状態（名札と要素）。入れなかったら `error`（認可で断れば `unauthorized`） |
| `Set`（request） | presence | 入った人 → field | `slot`、`value`（JSON）。buffa の形（`SetRequestProto` の `slot`、`payload`）でも受け取る。field に直接入っていればそのバイト列のまま確定し、中継に入っていれば上流へ JSON で運ぶ（D18） |
| `Set` の応答 | presence | field → 頼んだ人 | 確定した変動 `(life, slot, rev, value)`（JSON）。確定しなかったら `error`（役が許さない要素なら `forbidden`、観客の割り当てを超えれば `quota_exceeded`。D47） |
| `Update`（event） | feed | field → 入っている人 | 要素 1 つぶんの変動。wire は buffa の `SlotUpdateProto`（`life`、`slot`、`rev`、`payload`）。値のバイト列の中身は変えない |
| channel を閉じる | presence | どちらからでも | 入る人が閉じる = 出ていく。field が閉じる = 止まった（feed も閉じる） |

`Join` の応答（状態 1 つ）の形:

```json
{
  "owner": "mako", "name": "studio", "place": "local", "life": 1795407248953,
  "slots": { "light": { "rev": 2, "value": 0.8 }, "camera": { "rev": 1, "value": "wide" } }
}
```

`Set` の応答の形（`Update` も、JSON で読むとこの形。受け取る側は buffa と JSON の両方を読む）:

```json
{ "life": 1795407248953, "slot": "light", "rev": 3, "value": 0.5 }
```

JSON の形の `value` は、値のバイト列を JSON として読んだもの（`SlotState::value()`）。JSON として読めないバイト列は、
バイトの数の配列になる（下の「実装して分かったこと」）。

入るときの順番:

1. 入る人は、`feed` の受け口を置いてから（`register_server_channel`）つなぎ、`presence` を開いて `Join` を送る
2. field は入る人を受け付け（その時点の状態と、以後の変動の購読を作る）、`feed` を開き
   （`open_server_stream`）、購読から `feed` へ書く係を立ててから、`Join` に応答する。
   つまり `Update` が `Join` の応答より先に届くことがある
3. 入る人は、応答の状態から Slave を作り、`feed` を吸い上げる係を立てる。
   応答より先に届いていた `Update` は、`feed` の中で待っていて、このとき合流する

`Join` の応答と `feed`、`Set` の応答と `feed` は、別の stream なので届く順番は決まらない。
受け取る側（Slave）が D15 の決まりで合流させる。

### 中継を通すとき

```
Origin ──QUIC──▶ Relay ──QUIC──▶ Leaf
 field            field relay      field watch / field set / 次の field relay
```

| 操作 | 中継で起きること |
|---|---|
| `Join` | 中継の手元の状態（名札と代は field のもの）を返し、中継の Slave の購読から `feed` へ書く係を立てる。中継の手元は、上流より遅れていることがある |
| `Set` | 中継の Slave から上流へ `Set` を運ぶ（D23）。上流で確定した変動は、応答の道で中継の Slave に合流し、下流へは応答と `feed` の両方で届く |
| 上流が止まる・切れる | 中継の Slave が閉じ、下流の `feed` と presence を中継の側から閉じる。以後は入れない（`stopped`） |
| 中継が止まる | 中継の Slave を手放して上流から出ていき、下流の `feed` と presence を閉じる。Origin と、ほかの中継・直結の Slave は動き続ける |

Origin から見ると、中継は入っている人 1 人。下流が何人いても、Origin が書く `feed` は中継 1 本ぶん。

`feed` の受け口を置いていないクライアント（たとえば unison の MCP から `Join` だけ呼ぶ）も入れるが、
`feed` は受け取られずに捨てられる。field の側は、最初の変動を `feed` に書けなかった時点で
presence も閉じる（出ていったことになる）。`feed` を失ったまま入っている人は残らない。

## モデルとの対応

| Quint のモデル | 実装 |
|---|---|
| `registry` | `Host` |
| `Field { place, running, life, slots }` | `core::Field`（`slots` と `life` は中の `sync::Origin`） |
| `SlotState { rev, value }` | `sync::SlotState`（値は `payload` のバイト列） |
| `isJoined` / `joined` | `core::Field::visitors` |
| `seen`（手元の Slave） | `sync::Slave`（client では `client::FieldSlave` の中の `sync::ConnectedSlave`） |
| `via`（中継） | `Slave::follow(&slave)` で作った下流の Slave。QUIC では、`Host::relay` に預けた `FieldSlave`（`relay::RelayHandle` の中の `sync::Relay`）に入った下流の Slave |
| `create` | `Host::create`（`field up`。鍵が正しくなければ作らない。D29） |
| `join` | `Join` → `FieldHandle::join` → `core::Field::join` |
| `joinVia` | `Slave::follow(&relay)`。QUIC では、`field relay` の待ち受けに `Join` → `RelayHandle::join` |
| `leave` | presence が閉じる → `Presence` を手放す → `core::Field::leave`。Slave を手放す → 下流の購読が終わる。中継が止まる（`RelayHandle::stop`）→ 中継の Slave を手放す |
| `setSlot` | `FieldHandle::set` / `FieldHandle::set_bytes`（`field up` の標準入力は `set`） |
| `requestSet` / `commit` | `Slave::set` → `Set` → `FieldHandle::set_bytes` → `sync::Origin::set_bytes`。中継を通すときは `Set` → `RelayHandle::set_bytes` → 中継の Slave の上流への口 → `Set` → … |
| `receive`（Feed） | `ConnectedSlave` の吸い上げる係 → `Inlet::apply` → `Slots::merge` |
| `receive`（Reply） | `Slave::set` が応答を `Slots::merge` |
| `stop` | `FieldHandle::stop`（`field up` の Ctrl-C / SIGTERM）→ `Origin::close` |
| `restart` | もう一度 `field up`。代は起動時刻なので前より大きい |
| `streamLatest` の間引き | 購読が、変わった要素の今の値だけを返す |
| `DISCARD_OLDER` / `CHECK_LIFE` | `Slots::merge` |

テストの名前は、できるだけモデルの場面の確かめに揃えてある（`slotsMergeInAnyOrderTest` → `slots_merge_in_any_order`）。

## sync の部品

同期の部品は、すべて club-unison の `unison::sync` にある（仕様 `spec/05-sync/SPEC.md`、設計 `design/sync.md`）。
field が使うものと、その使い道:

| 型・関数 | 役割 | field での使い道 |
|---|---|---|
| `SlotState` / `SlotUpdate` | 要素 1 つの状態と変動。値は `payload: Bytes`（複製は O(1)）。`value()` で JSON として、`decode_view` で protobuf として写さずに読む。`from_json` / `from_bytes` / `from_proto` で作る | 状態（`FieldSnapshot` の `slots`）と変動の中身。`field watch` などの表示は `value()` |
| `Slots` | 要素の集まり（IO なし）。`set` で確定（Origin）、`merge` で合流（Slave）、`changes_since` で「ある時点より後に変わった要素の今の値」 | （`Origin` / `Slave` の中） |
| `Origin` | 正本。`set_bytes`（`set` / `set_json` / `set_proto` はその便利な入口）/ `get` / `with_slot` / `snapshot` / `subscribe` / `close`。`subscribe` は、購読した時点の状態と購読を別々に返す。空の要素名は `Refused("bad_request")` で断る | `core::Field` の要素と代 |
| `Subscription` | 購読。`next()` で、購読した時点より後に変わった要素の今の値（途中の rev は畳まれる）。状態の写しは持たない | `runtime::Presence`、`observe` |
| `Slave` / `Inlet` / `Upstream` / `Source` | 手元の写しと、その流し込み口・上流への口・配り手。外れると、上流の返事を待っている `set` も `Closed` で終わる（D25） | `client::FieldSlave` が `Slave` として読める |
| `Relay` / `RelayPresence` | 上流に入っている写しを預かり、下流への配り手にする。頼みを運ぶ間 lock を握らない（D23） | `relay::RelayHandle` の中身 |
| `FeedSource` / `spawn_feed` | 配り手の変動を server 起点の feed へ書き続ける係。止まったら presence も閉じる | `protocol` の feed（`Presence` / `RelayPresence` を `Visit` にまとめて渡す） |
| `parse_set_request` / `into_set_reply` / `SetRequest` / `SetReply` / `JOIN` / `SET` / `UPDATE` | `Set` の検証（JSON と buffa の両方を受ける）と応答、名前 | `protocol` の `Set`。`SetRequest` の `payload` を JSON に戻さず `set_bytes` へ渡す（中継が上流に届かなかったときだけは、中継の鍵をログに残すため field が応答を作る） |
| `FeedAcceptor` / `ConnectedSlave` / `JoinError` / `FEED_PATIENCE` | 入る側: feed の受け口、入った後の写し（吸い上げる係と、同時に出す頼みの抑え。抑える数は `MAX_SETS_IN_FLIGHT`、D21） | `client`（`MAX_SETS_IN_FLIGHT` は `ConnectedSlave` の中で使われ、field からは直接使わない） |

field が使わないもの: `SyncServer` / `serve_sync_channel` / `register_sync_channel` / `SyncTarget` /
`ConnectedSlave::join` と、unison 側の `Join` の中身（`JoinRequest` / `JoinReply`）。理由は D28。

## テスト

```bash
cargo test
```

| 段 | 場所 | 件数 | 内容 |
|---|---|---|---|
| core | `src/core.rs` | 29 | アドレス（`~<name>` / `@<owner>~<name>`）の読み書きと、読まない形の境界、全角チルダの読み替え、`#`（Room）の案内（D29）、名前が空の field は作れない。操作ごとの振る舞い。`set_bytes` は JSON でないバイト列もそのまま正本にし、`set` と同じ rev の列・同じ断り方。`with_slot` で protobuf を写さずに読む。IO なし |
| runtime | `src/runtime.rs` | 12 | 受け取りが遅い人には最新だけが残る、戻らない、先に進まない、止まる。`set_bytes` のバイト列は、タスクへ渡す間に写されない（同じバッファのまま） |
| relay | `src/relay.rs` | 4 | field が足したものだけ: 中継に入ると上流の field の名札が付いた状態と以後の変動が来る、上流が止まる・中継が止まると `FieldError::Stopped` で入れない、`set_bytes` のバイト列が写されずに上流の正本になる。IO なし（同じプロセスの Origin を上流にする。本番の `field relay` は上流が QUIC の presence なので、写さないのは同じプロセスの中だけ。D18） |
| host | `src/host.rs` | 10 | 複数の field、同名・別の持ち主、重複、中継を field と並べて置く、中継と field は同じ鍵に置けない、正しくない鍵（名前が空など）では作らない、持ち主が空の `~studio` を作れる、`all_fields` は field と中継を持ち主 → 名前の順で返す（手元の field が先頭） |
| auth | `src/auth.rs` | 15 | トークンはテストの中で Ed25519 の鍵を作って署名する（`tests/common/mod.rs`）。`can_set` の境界、正しいトークンと Guest のトークンの中身、JWKS の読み込み（ほかの種類の鍵を飛ばす、使える鍵が 0・重なった `kid` は断る）、`kid` の選び方、`alg` の偽装（`none` / `HS256` など）と `crit`、署名・中身の改ざんと形の崩れ、`exp` / `nbf` の 30 秒の境界、`aud` の文字列と配列、別の field のトークン、使えない `sub`、知らない `role`、鍵の差し替え、`AuthPolicy` |
| protocol | `src/protocol.rs` | 3 | トークンの無い `Join` の JSON は前と同じで、`Debug` にトークンが出ない、スキーマ（`schemas/field.kdl`）の名前が unison の運び方の名前（`Join` / `Set` / `Update`）と `List` と同じ、field の断りが `bad_request` / `stopped` に読み替わる |
| 常駐の計算 | `src/service.rs` | 14 | `--jwks` を `ProgramArguments` に載せる、`0.0.0.0` / `[::]` を loopback に読み替える、本番と試験用ラベルの置き場（D37）、`club.chronista.field` の外のラベル・使えない文字・相対の置き場は断る、本番のラベルのまま置き場だけを差し替えるのは断る、試験用ラベルは本番のポートと本当の `HOME` を断る（本番のラベルは見ない）、`ProgramArguments` は退避した実行ファイルのフォアグラウンドの `up`（`-d` を付けない）、plist は `KeepAlive = { SuccessfulExit = false }` で文字をエスケープする、`launchctl print` は一段目だけを読む（入れ子の `state` / `pid` を拾わない）、退避は一時ファイルから rename（inode が変わる・0o755・一時ファイルが残らない・同じファイルなら写さない）、ログの最後の行。どの OS でも動く |
| コマンド | `src/main.rs` | 14 | 要素の表示で改行や制御文字を逃がし、長い行を切る、`--jwks` が無ければ外の待ち受けを断り、あれば許し、読めない JWKS では loopback でも断る、`--jwks` / `--token` を取るコマンド、引数なしの `field up` は `~hq` を `[::1]:7879` で、`up -d` / `--detach`・`ps`（`--field` を省くと指定なし @ `[::1]:7879`、旧い指定・`--field` も通る）・`down`・`remove` / `rm` が読める、`--field` は何度でも（同じアドレスは断る）、旧い `--owner` / `--name` も通る（`--name` だけなら持ち主は空）、混ぜた指定・`--owner` だけ・鍵にならない指定は断る、`watch` / `set` / `relay` は省くと指定なし（一覧を聞く）、一覧から選ぶ（1 つならそれ、無い・複数なら一覧を添えて断る）、複数の field のときの `--set` と標準入力の形、旧い記法（`#`）の `<TARGET>` は案内して断る（D30、D31、D38〜D40） |
| quota | `src/quota.rs` | 5 | 値の詰め直しと大きさ・名前の境界、空とみなすのは `presence.<sub>.<rest>` の `null` だけ、1 人の要素と名前の上限、ほかの入口から置かれた要素も数える、最後の退室と場所の戻し |
| 結合 | `tests/presence.rs` | 44 | 本物の QUIC。**観客の割り当て**（D47〜D50）: 5 MiB の JSON でない値・詰めると膨らむ JSON・16 KiB 超・深い入れ子・長い名前・17 個めを断る、40 人が全体の上限まで埋めても演者も観客も入れる、最後のタブが出ていくと片付いて後から入った人には見えず、戻ってきた人の変動は全員に届く、中継でも同じで、すぐ戻った人の値は消えず、中継が止まるときも片付く。**認可**: トークンが無い・壊れている・別の鍵・別の field・期限切れはどれも `unauthorized`（一覧には答える）、演者 2 セッションが互いの置き換えを受け取る、観客は変動を受け取り、自分の要素だけ確定してほかは `forbidden` で正本が変わらない、演者の資格で上流に入った中継でも、下流の観客の `forbidden` は中継で返る。**List**: 空・`~hq` 1 つ・field と中継の混在（持ち主 → 名前の順）を `FieldSlave::list` でも生の JSON（`{"fields":[{"owner":…,"name":…}]}`）でも確かめる、一覧の後に入っている人はいない、field でないサーバには `Network` で失敗してつながりを残さない、同じ presence で `List` → `Join` → `Set` → `List` → `Set` が通る（Lnx / Ladyland / DarkNight の入り方）。**手元の field**: 持ち主が空の `~studio` に Join・Set・中継が通り、`@mako~studio` とは別物。名前が空の `Join` は `no_such_field`。入る → 状態、Origin の変動が Slave に届く、Slave からの頼みが確定して他の Slave にも届く、何人もが入り混じって置き換えても全員が揃う、遅い利用者でも Slave は最新、QUIC の Slave を中継にする、出ていく、止まる、別々の field、断られる頼み、1 つの Slave から 3000 の頼みを一度に出しても全部確定する、feed を受け取らないクライアントは外される、入るのに失敗してもつながりが残らない。**QUIC の中継**（`Origin ──QUIC──▶ Relay ──QUIC──▶ Leaf`）: Origin の変動が Leaf に届く、Leaf の頼みが Origin で確定して中継・別の Leaf・直結の Slave に揃う、何人もが入り混じって置き換えても揃う、Leaf が出ていっても残りは動く、中継が止まるとその下流だけ外れる、Origin が止まると中継にも下流にも伝わり入れなくなる、3 段（`Origin → Relay 1 → Relay 2 → Leaf`）で上り下りが通る、上流の返事を待つ頼みがあってもほかの Leaf は入れて頼め、中継は空の要素名を上流へ運ばずに断り、中継を止めると返事待ちの頼みも終わる（`slow` にだけ返事をしない偽の上流で）。**値のバイト列**: 持ち主が置き換えた protobuf と JSON でないバイト列が、feed を通って直結の Slave にも中継を経た Leaf にもそのまま届き、`with_slot` + `decode_view` で読める。presence に buffa の形で届いた `Set` の値が、JSON に戻されずにそのまま正本になり、ほかの人にも feed でそのまま届く（`protocol` の `set` を JSON の往復に戻すと落ちることを確かめた）。`set(Value)` が作る詰めた JSON は、`Join` の応答と `Set` の頼み・応答（JSON の道）を通っても正本とバイト単位で同じ（JSON を整形して書く形に変えると落ちることを確かめた） |
| 常駐 | `tests/daemon.rs`（Unix） | 9 | **認可**: 外の待ち受けは `--jwks` が無い・読めないと断る、`0.0.0.0` で待ち受けた `up --jwks` に `ps`（トークンなしは「認可あり」、ありは中身）・`set`（引数と環境変数）・`relay`（上流 `--token`、下流 `--jwks`）が通る、置いていない field を `ps` が `running` と言わない、1 MB の名札で断られ続けてもログが太らない。本物の `field` コマンドを動かす。引数なしの `up` は `~hq` で、標準入力が `/dev/null`（すぐ閉じる）でも終わらず、QUIC で `~hq` に入って頼める、SIGTERM で「止める」と出して exit 0 で終わる。1 プロセスで `~studio` と `@mako~live` を動かし、`--set "<TARGET> …"` が指した field にだけ入る。`--field` なしの `field relay` が上流の `~hq` を中継し、SIGTERM で exit 0。`--field` なしの `set` / `watch` / `ps` が、ただ 1 つの `~hq` に入る・表示する。field が 2 つなら `set` / `watch` / `relay` は一覧を添えて断り、`--field` で選べば入れ、`ps` は 2 つとも順に表示する。誰も待ち受けていなければ `ps` は `stopped` で exit 0、`set` は「聞けない」で失敗する（3 秒で諦める） |
| ライフサイクル | `tests/service.rs`（Unix） | 3（ほかの OS では 2） | **macOS の認可あり**: `up -d --jwks` を `[::]` で。前から別の field がポートを持っていれば失敗して何も残さない、トークンなしで起きたと確かめて返る、plist の `--jwks` は絶対パス。試験用ラベルで本番のポート・本当の `HOME` の `up -d` は断り、何も置かない（どの Unix でも）。**macOS**: 本物の launchd に、一意な試験用ラベル・一時ディレクトリ・空いているポートで `up -d` → QUIC で入って頼む → `ps`（running、要素 2 個）→ `down`（plist は外れ、実行ファイルとログは残り、入れない）→ `ps`（stopped でも exit 0）→ `down` をもう一度（冪等）→ `up -d` → `rm`（plist・実行ファイル・ログが消える）→ `remove` をもう一度（冪等）。panic しても Drop で `bootout` して置き場を消す。**ほかの OS**: `up -d` / `down` / `remove` / `rm` は断り、`ps` は `stopped` で exit 0 |

同期のコアと中継そのものの振る舞い（前は `src/sync.rs` の 27 件と `src/relay.rs` の 7 件）は、club-unison の側で確かめる
（`crates/unison-protocol/tests/test_small_sync.rs`。QUIC の運び方は `test_medium_sync.rs`）。field の側に同じテストは置かない。

結合テストは、続けて 15 回と、6 本並べて 5 回（30 回）の計 45 回回して、落ちなかった（2026-11-23、macOS。
`unison::sync` へ切り替えた後にも同じ回数を回し、落ちなかった）。club-unison 2.4 に追随した後は、続けて 15 回と 6 本並べて 3 回（計 33 回、
2026-11-24、macOS）回して、落ちなかった。moody-blues も別に、`json_values_keep_bytes_through_presence` を足す前の 25 件を
続けて 40 回と 6 本並べて 15 回（計 130 回）回して、落ちなかった。

## 実装して分かったこと

### 入る人が開く channel の event は、黙って捨てられることがある

club-unison 2.3 の `UnisonChannel` は、届いた event を受け取る側の待ち行列（256 件）に入れ、
満ちていると捨てる（`channel.rs` の `try_deliver`）。request の応答を止めないための作りで、
event は「取りこぼしうる」扱いになっている。

前の版の `Tick` はこの道を通っていた。`Tick` は状態を丸ごと運ぶので次の `Tick` で追いつけたが、
要素ごとの変動は、ある要素の最後の変動が捨てられると、その要素が次に変わるまで古いまま
（モデルの反例 3 と同じ形）。そこで `feed` を field の側から開く stream に移した（D14）。
こちらは受け取る側が直接読むので、取りこぼさない。

### 入る人が開く channel の request も、黙って捨てられることがある

field の側（`UnisonChannel`）は、presence に届いた request も event と同じ待ち行列（256 件）に入れ、
満ちていると捨てる。field は request を 1 つずつ処理するので、1 つの Slave から一度に大量の `Set` を出すと、
あふれたぶんは確定されず、頼んだ側は応答を待ったまま 30 秒で時間切れになる
（moody-blues のレビューで測った値: 一度に 3000 で 474、6000 で 1008 が捨てられた）。
捨てられた頼みは確定していないので、状態は食い違わない。困るのは、捨てられることと 30 秒待つこと。

クライアントの側で、同時に出す `Set` を 128 までに抑えた（D21）。結合テストで、一度に 3000 出して全部確定する。
抑えているのは 1 つの Slave の中だけで、presence を何本も開く相手には効かない（field の側で request を
並行に処理する、待ち行列を大きくする、などは別の話）。

### channel を閉じても、返事待ちの request は解かれない

club-unison 2.3 の `UnisonChannel::close` は、受け取り係を止めて stream を閉じるが、返事を待っている request
（`pending`）は解かない。request は時間切れ（30 秒）まで待ち続ける（つながりが切れたときは、受け取り係が
全部を error で解く）。

吸い上げる係（client）は、feed が終わると自分で presence を `close` する。だから、上流が止まった・切れたとき、
返事を待っていた `Slave::set` は、つながりの終わりとしては解かれず、時間切れまで待つ。
中継では、両側でこれが起きる。中継を止めると、中継の Slave の吸い上げる係が上流への presence を閉じ、
下流の頼みを上流へ運んで返事を待っていた中継の側のタスクが残る。下流の側も、中継が feed を閉じると
自分の吸い上げる係が presence を閉じるので、返事を待ったまま残る。

そこで `Slave::set` が、Slave が上流から外れた時点で待つのをやめるようにした（D25）。
sync の `pending_set_ends_when_slave_is_closed` / `pending_relayed_set_ends_when_relay_leaves`、
中継の `stop_ends_pending_set`（いまは club-unison の `relay_handle_stop_ends_pending_set`）、
結合テストの `relay_waiting_upstream_holds_up_no_other_leaf` は、
どれも直す前は時間切れ（5 秒）で落ちた（結合テストは moody-blues のレビューで、D25 を外して確かめた）。
結合テストで頼みを終わらせるのが、中継の側（`stopped` を返す）か、下流の側（`Closed` で終わる）かは、競争で決まる。
中継に限らず、Origin に直接入っている Slave でも、Origin が止まったときに返事を待っていた頼みは同じように終わる。

初めは「閉じた」を変動の知らせ（`Version`）で待たせていた。これだと、変動が 1 つ合流するたびに、返事を待っている
頼みが全部起きる。1 つの Slave から 3000 の頼みを一度に出す結合テストが、0.35 秒から 1.1 秒に遅くなった
（moody-blues のレビューの指摘から測った）。「閉じた」だけの知らせを分けて、元の速さに戻した
（sync の `pending_set_is_not_woken_by_updates` が、変動では起きないことを確かめる）。

### 下流からは、中継が止まったのか field が止まったのか区別できない

中継が止まっても、その上流が止まっても、下流には feed と presence が閉じられることしか届かない。
`field watch` はどちらも「field が止まった」と表示する。理由を運ぶ道は、いまは無い。

### 遅い利用者がいても、Slave は最新

手元の利用者が `changed()` を呼ばなくても、Slave は裏で `feed` を吸い上げ続ける。
結合テストで、利用者が見ないまま 200 回置き換えると、Slave は rev 200 になっており、
利用者が見に来たときに受け取るのは、畳まれた最新の 1 つだけだった（`slow_consumer_slave_is_always_current`）。

送る側（field）で畳まれるのは、`feed` への書き込みが詰まったときに限られる。
いまの大きさ（loopback、値が小さい）では詰まらず、送る側で畳まれる様子は測っていない。

### presence を通ると、JSON でない値は化ける

club-unison 2.4 で、`unison::sync` の値の正本はバイト列（`Bytes`）になり、`feed` は buffa（`SlotUpdateProto`）で
値のバイト列を中身を変えずに運ぶようになった。一方、field の presence は JSON の channel のまま（`Join` の中身と応答が
field の名札を持つ serde の型なので）。JSON の channel は、`SlotState` / `SlotUpdate` / `SetRequest` を
`{ "rev", "value" }` などの JSON の形で運び、`value` には値のバイト列を JSON として読んだもの（`value()`）が入る。

結合テストの形で測った（2026-11-24）:

| 道 | JSON でないバイト列 `08 96 01` | JSON の object `{"b":1,"a":2}` |
|---|---|---|
| `feed`（buffa） | そのまま届く | そのまま届く |
| `Join` の応答（JSON） | `[8,150,1]` に化ける | 意味は同じ。キーは並べ替わる（`{"a":2,"b":1}`） |
| `FieldSlave::set_bytes` → `Set`（JSON）→ Origin | `[8,150,1]` で確定し、応答もその形 | 意味は同じ。キーが並べ替わった形で確定する |
| `Set` を buffa の形で field に直接送る → Origin | そのまま確定する（応答は JSON の形） | そのまま確定する（JSON の形の応答では、キーが並べ替わる） |
| `Set` を buffa の形で中継へ送る → Origin | `[8,150,1]` で確定する（中継が上流へ JSON で運ぶ） | キーが並べ替わった形で確定する |
| `RelayHandle::set_bytes`（上流が QUIC の field）→ Origin | `[8,150,1]` で確定する | キーが並べ替わった形で確定する |

`FieldSlave` は `Slave` として `set_bytes` / `set_proto` を持つが、field の presence を通る限り、
JSON でない値は Origin で化けた形のまま確定する。JSON の値も、詰めていない形やキーの順番は保たれない。
一方、`set(Value)` が作る形（詰めた JSON。serde_json の既定でキーは並べた順）は、どの道を通っても同じバイト列に戻る
（結合テストの `json_values_keep_bytes_through_presence`）。だから field の値は当面この形に限る（D18）。
protobuf を端から端まで通すには、presence を buffa にする（「この先」）。

buffa の形の `Set` を受けるかどうかは、unison の `parse_set_request` が、先頭の空白を読み飛ばした最初のバイトが
`{` かどうかで見分ける。`SetRequestProto` の先頭は要素名のタグ `0x0A`（改行と同じ値）なので、要素名の長さが
123 バイト（長さの値が `{` と同じ）のときや、長さが空白と同じ値（9・10・12・13・32 バイト）で要素名が `{` から始まるときは、
JSON と見なされて `bad_request` で断られる（moody-blues のレビューで測った。club-unison の側の話で、field では直さない）。

### 確かめていないこと

- 自分のマシンの外からの接続。`0.0.0.0` / `[::]` / LAN のアドレスで待ち受けることまでは確かめたが、つないだのは loopback だけ
- 本物の Chronista Hub が出したトークンと公開鍵（契約に沿ってテストの中で作ったもので確かめた）
- 長時間の動作、多数の接続（1000 人など）、多数の中継・深い段数（確かめたのは 3 段まで）
- 中継が上流に届かない（`unreachable`）場面。結合テストでは起こしていない（request の時間切れ 30 秒を待つため）
- 中継を通した下流の頼みの速さ。1 本の presence の頼みは 1 つずつ上流へ運ぶので、1 人あたり 1 往復ずつかかる（D23）。測っていない
- クラウドに置いたときの動き

### 認可の限り

- **CLI は loopback の外へつなげない**: `FieldSlave` は証明書を検証しない（`insecure_localhost`）ので、club-unison が
  loopback 以外を断る。`field watch` / `set` / `ps` / `relay` の上流が別のマシンへつなぐには、証明書の検証が要る
- **外で待ち受けるときの証明書は、club-unison の既定（自己署名）のまま**: 入る側が証明書を確かめなければ、間に入った者に
  `join_token` を読まれ、期限まで使い回される。トークンを 1 回限りにするしくみ（`jti`）は無い
- **入った後は確かめ直さない**: 期限が切れても、Hub で権利を取り消しても、つながっている間は続く
- **片付けた要素の名前は残る**: 正本には名前と `null` が field の止まるまで残る（1 人 64 名まで。`Join` の応答には載らない）。
  違う `sub` のトークンの数だけ増えるので、Hub が Guest の `sub` を出す数に左右される。無くすには `unison::sync` に消す操作が要る
- **中継が不意に切れると片付かない**: 中継のプロセスが落ちる・上流とのつながりが切れると、下流の観客の要素が上流に残る
  （上流からは、演者である中継が置いたものに見える）。大きさは全体の上限（4 MiB）に数えられるので `Join` は塞がないが、
  その分だけ観客が置ける場所が減る。同じ人がその要素をまた置いて出ていけば片付く
- **同じ人が field と中継の両方から入ると**: セッションは入口ごとに数えるので、両方から同じ要素を置いていると、
  片方の退室でその要素が空になる（次に置き換えれば戻る）
- **全体の上限は、中継をまたぐと厳密ではない**: 複数の入口で同時に運んでいる途中のぶんは、互いに見えない
- **演者は限らない**: 演者が大きな要素を置けば、いまも `Join` の応答がフレームに収まらなくなる
- **観客の変動もログに残る**: `up` / `relay` は変動を 1 行ずつ表示し、常駐ではログのファイルに入る。1 行は 300 文字までに切り、
  名前の制御文字は逃がすが、行の数は抑えていない
- **`--jwks` の無い中継は資格を貸す**: 上流に演者のトークンで入った `field relay` を `--jwks` なしで立てると、同じマシンの
  誰でも演者として上流に頼める（loopback だけ。起動のときに注意を出す）
- **`up -d` の `--jwks` は symlink の先に固定される**: 絶対パスにするとき symlink を解くので、symlink の付け替えで鍵を
  差し替えても、起こし直した常駐は前のファイルを読む
- **公開鍵は起動のときに読むだけ**: Hub が鍵を替えたら、JWKS のファイルを置き直して起こし直す（自動の取り直しは CF3）

## この先

| 項目 | 内容 |
|---|---|
| presence を buffa に | `Join` / `Set` の中身と応答を buffa にし、protobuf の値を端から端まで（`Join` の応答・`Set` の頼みと応答も）バイト列のまま通す。`Join` の名札の載せ方と `schemas/field.kdl` が変わる。いまは値を JSON に限っている（D18、「presence を通ると、JSON でない値は化ける」） |
| 中継の案内 | どの中継に入るかを案内する・中継が止まったら別の中継や Origin へつなぎ替える。住所・認可と一緒に |
| 要素ごとの道 | 要素ごとに `feed` を分ける・優先度をつける。合流の決まり（D15）はそのまま使える |
| 公開鍵の取り直し | Hub の JWKS を取りに行き、`JwksStore::replace_from_json` で差し替える（CF3） |
| 外とつなぐ証明書 | 外で待ち受ける field の証明書と、入る側の検証（「認可の限り」） |
| 要素を消す操作 | `unison::sync` に足し、片付けた観客の要素を名前ごと消す。中継が不意に切れたときの、上流での片付けも（「認可の限り」） |
| クラウドに置く | 同じプログラムを置く。証明書が先に要る |
| ポート番号 | 台帳で正式に取る |
| ほかの OS の常駐 | `up -d` / `down` / `remove` を systemd のユーザーユニットでも。いまは macOS の launchd だけ（D37） |
| 何を置くか | U2。要素の種類と中身の形 |
| ブラウザから入る | 同じサーバに WebTransport の入口を足す。2026-11-21 の unison の調べ（`mem_1CgkvMWbDW7Tne5DwRxhjD`）では、TS / Swift のクライアントは相手から開かれる stream を identity の 1 本しか受けない。`feed` を受けられるようにするのが先 |
