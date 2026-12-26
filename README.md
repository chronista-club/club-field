# club-field

Chronista Club の **field** を動かすプログラム。

field は、状態を持って動き続ける場。ユーザは自分の field を持つ。
field の中身は、名前の付いた要素（slot）の集まりで、要素ごとに値と番号（rev）を持つ。

field に入った人の手元には、field の写し（Slave）ができる。Slave は field（Origin）と自動で同期し、
手元は通信を意識せず、Slave を読み、Slave の変動を待つだけでよい。手元から置き換えたいときは、
Slave から頼むと、Origin が確定して全員に届ける。

## 状態

まだ始めたばかり。いま動くのは「自分の field を手元で持ち、入った人の手元に写しができる。写しは QUIC で、さらに下流へ中継できる」まで。

| できること | まだ無いもの |
|---|---|
| field を持つ（起動する） | 何を置くか（要素の種類と中身の形） |
| 入る / 出ていく | 描画するクライアント |
| 要素を置き換える（持ち主が直接 / 入った人が頼む） | 住所 |
| 入場の認可（Chronista Hub の `join_token`）とロール（演者 / 観客） | Hub からの公開鍵の自動の取り直し |
| 手元の写し（Slave）が自動で同期する | クラウドの置き場 |
| 写しを、さらに下流の写しへ中継する（同じプロセスの中） | どの中継に入るかの案内、つなぎ替え |
| QUIC で下流を待ち受ける中継（`field relay`。何段でも） | |
| 止まる / 立ち上がり直す | |
| 常駐させる・様子を見る・止める・片付ける（`field up -d` / `ps` / `down` / `remove`。macOS） | ほかの OS の常駐 |

待ち受けは、認可が無ければ自分のマシンの中（loopback）だけ。`--jwks` で認可を有効にすると、外から届くアドレスでも待ち受けられる。

## 動かす

```bash
cargo run -- up                              # 手元の field `~hq` を [::1]:7879 で持つ（引数なしで動く）
cargo run -- watch                           # 別の端末で。入って、手元の写しの変動を見る
cargo run -- set   light 0.8                 # 別の端末で。入って、置き換えを頼む
```

field は `--field <TARGET>` で指す。`<TARGET>` は `~<name>`（手元の field）か `@<owner>~<name>`（例: `@mako~studio`）。
シェルでは `'~studio'` のように引用符で囲む（囲まないと、シェルが `~studio` をホームディレクトリとして開こうとする）。
全角の `〜` / `～` も `~` として読む。`#` は Chronista Hub の Room（`@<handle>#<slug>`）の記号なので、field では断る。
旧い `--owner <owner> --name <name>` も使える（`--name` だけなら持ち主は空）。

どのローカル field を開くかの正本は `field up` だけ（省くと `~hq`）。入る側の `watch` / `set` / `relay` / `ps` は
field の名前を持たない: `--field` を省くと、つなぐ先に一覧（presence の `List`）を聞いて、1 つならそれに入る
（`ps` は全部を表示する）。動いている field が無い・複数なら、一覧を添えて断る（`--field <TARGET>` で選ぶ）。
Lnx / Ladyland / DarkNight も、同じ `List` を `Join` の前に呼んで入る先を決める
（応答は `{"fields":[{"owner":"","name":"hq"}]}`。持ち主 → 名前の順）。

```bash
cargo run -- up    --field '~studio' --set light=0.5                     # 初めに要素を置く
cargo run -- up    --field '~studio' --field '@anycreative~anycreative-hq' # 1 つのプロセスで複数の field
cargo run -- watch --field '@anycreative~anycreative-hq'
```

`field up` の端末に `<要素> <値>`（例: `camera wide`）を打つと、持ち主として直接置き換えられる
（field が複数なら `<TARGET> <要素> <値>`、`--set` は `"<TARGET> <要素>=<値>"`。1 つのときも頭に `<TARGET>` を付けてよい）。
値は JSON として読み、読めなければ文字列として扱う。

既定の待ち受け（`field up`）とつなぐ先（`watch` / `set` / `relay`）は `[::1]:7879`（Ladyland の既定と同じ）。
launchd などで常駐させてよい: 標準入力が閉じても終わらず、SIGTERM（か Ctrl-C）で field を止めてから終わる。

### 常駐させる（Compose 風、macOS）

```bash
cargo run --release -- up -d    # ~hq を [::1]:7879 で常駐させ、入れるのを確かめてすぐ返る（up と同じ引数が使える）
field ps                        # LaunchAgent・pid・退避した実行ファイル・ログ・置いてある field に QUIC で入れるか（止まっていても exit 0）
field down                      # 止めて LaunchAgent を外す（退避した実行ファイルとログは残る）
field up -d                     # 次からは退避した実行ファイルで、ビルドなしに起きる
field remove                    # （rm）止めて、LaunchAgent・退避した実行ファイル・ログを消す
```

| 何 | どこ |
|---|---|
| 退避した実行ファイル | `~/.local/share/club-field/bin/field`（`field` はこれを指す。PATH に入れておくと楽） |
| LaunchAgent | `~/Library/LaunchAgents/club.chronista.field.plist`（ラベル `club.chronista.field`） |
| ログ | `~/Library/Logs/club-field.log`（`tail -f` で見る） |

常駐は SIGTERM で止まれば（`down`）起こし直さず、異常に終わったときだけ launchd が起こし直す。
試すときは `CLUB_FIELD_SERVICE_LABEL`（例 `club.chronista.field.test.1`）と `CLUB_FIELD_SERVICE_HOME`（一時ディレクトリ）で
本番と分ける（試験用ラベルで本番のポート 7879・本当の `HOME` は断る）。

VP からは Chains で同じことができる（`.vp.kdl`、slot `club-field`）:

| Chain | すること |
|---|---|
| `field:up` | 退避した実行ファイルがあれば `up -d`。無ければ `cargo build --release` して `target/release/field up -d` |
| `field:ps` | `field ps`（退避した実行ファイル → `target/release/field` → `cargo run --release` の順に探す） |
| `field:down` | `field down`（同上） |
| `field:remove` | `field remove`（同上）。作業ツリーの変更を常駐に入れ直すときは、これの後に `field:up` |

```bash
vp chain list               # 4 本が出る
vp chain run field:up
```

中継（`Origin ──QUIC──▶ Relay ──QUIC──▶ Slave`）:

```bash
cargo run -- relay --listen '[::1]:7881'                     # 上流のただ 1 つの field（~hq）に入り、下流を待ち受ける
cargo run -- watch --connect '[::1]:7881'                    # 中継を通して入る（中継も List に答える）
cargo run -- set   --connect '[::1]:7881' light 0.8          # 中継を経て field で確定する
cargo run -- relay --field '@mako~live' --listen '[::1]:7882'  # 上流に field が複数なら --field で選ぶ
```

中継の先に、さらに中継を重ねられる（`--connect` に中継の待ち受け先）。
中継は、上流が止まると下流を外して終わる。Ctrl-C か SIGTERM なら上流から出ていき、下流を外して終わる。

### 認可を付ける

```bash
cargo run -- up --field '@mako~live' --listen '[::]:7879' --jwks hub-jwks.json   # Hub の公開鍵（JWK Set）を渡す
export CLUB_FIELD_JOIN_TOKEN=…                                                   # Hub が出した join_token（--token でも渡せる）
cargo run -- watch --field '@mako~live'
cargo run -- relay --field '@mako~live' --listen '[::]:7881' --jwks hub-jwks.json  # 上流にはトークンを見せ、下流にはトークンを求める
```

| 役（トークンの `role`） | 置き換えられる要素 |
|---|---|
| `performer` | すべて |
| `audience` | 自分専用の `presence.<sub>.<rest>` だけ（ほかは `forbidden`） |

トークンは EdDSA（Ed25519）の JWT で、field は公開鍵だけで確かめる（DB も Hub への問い合わせも無い）。
正しくなければ `unauthorized`。一覧（`List`）はトークンなしでも見える。`up -d` にも `--jwks` を渡せる。
`field` コマンドからつなげるのは、いまは loopback だけ（証明書を検証しないため）。

## 確かめる

```bash
cargo test              # プログラムのテスト（結合テストは本物の QUIC を loopback で張る。macOS では試験用ラベルで本物の launchd にも載せる）
vp chain check          # VP Chains の定義の検証
docs/model/check.sh     # モデルの検査（Quint。bun が要る。3 分ほど。認可だけなら `check.sh auth` で 10 秒ほど）
```

## 文書

| 何 | どこ |
|---|---|
| 仕様（何を、なぜ） | [docs/spec/01-field.md](docs/spec/01-field.md) |
| モデル（どう振る舞うか。Quint） | 配達 [docs/model/field.qnt](docs/model/field.qnt)、認可とロール [docs/model/auth.qnt](docs/model/auth.qnt) |
| 設計（どう作ったか） | [docs/design/01-field-program.md](docs/design/01-field-program.md) |

## 構成

| 層 | ファイル | 役割 |
|---|---|---|
| 同期（汎用） | [club-unison](https://github.com/chronista-club/club-unison) の `unison::sync` | Origin ↔ Slave の同期、QUIC の運び方、中継。field を知らない。field からは `field::sync` の名で見える |
| field | `src/core.rs` ほか | 名札（持ち主・名前・場所）、入る・出ていく・止まる、中継に名札を付ける（`src/relay.rs`）、QUIC の入口、認可とロール（`src/auth.rs`） |
| 常駐 | `src/service.rs`・`src/daemon.rs`・`.vp.kdl`・`scripts/chains/` | 置き場・LaunchAgent・ライフサイクル（`up -d` / `ps` / `down` / `remove`）、VP Chains |

`unison::sync` は crates.io の `club-unison` 2.4 から入っている。いまは 2.5（`Cargo.toml` は `club-unison = "2.5"`、
既定の証明書が ECDSA P-384、鍵交換が耐量子ハイブリッドの X25519MLKEM768）。
要素の値の正本はバイト列（`bytes::Bytes`）だが、入る人の道（presence）が JSON なので、field の値はいまは
`set` が作る形（詰めた JSON）に限る（設計の D18）。

## ライセンス

MIT
