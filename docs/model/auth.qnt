// field の認可とロール境界のモデル
//
// 仕様: docs/spec/01-field.md（「認可とロール」）
// 確かめ方: docs/model/check.sh auth
//
// 入場者は、演者（Performer）か観客（Audience(sub)）。Origin に直結するか、中継（Relay）を通して入る。
// 中継は Performer の資格で上流の Origin に入っている。だから Origin から見ると、中継が運んできた頼みは
// どれも Performer の頼みに見え、元の頼み手が誰かは分からない。観客を止められるのは中継の入口だけ。
//
// ここで扱うのは「誰の頼みが、どの要素を書き換えうるか」だけ。変動が届くまでの道のりは field.qnt、
// 署名・期限などのトークンの検証は src/auth.rs のテストが受け持つ（ここでは、ロールは正しく分かっている）。
//
// 入口の検査は切り替えられる（下の const）。組み合わせは末尾の 3 つのモジュール:
//   enforced     Origin でも中継でも、入口でロールを検査する（実装が選んだもの）
//   naiveRelay   中継が検査せず、そのまま上流へ運ぶ（Origin の検査に任せる）
//   naiveOrigin  Origin が検査しない（中継だけが検査する）

module auth {
  // ── 切り替え ────────────────────────────────────────

  // true = Origin の入口で、頼みごとにロールを検査する
  const CHECK_ORIGIN: bool

  // true = 中継の入口で、頼みを上流へ運ぶ前にロールを検査する
  const CHECK_RELAY: bool

  // ── 型 ──────────────────────────────────────────────

  type Person = str
  type Role = Performer | Audience(str)

  // 要素: ステージ要素（"light" など）か、観客個別要素 `presence.<sub>.<rest>`
  type Slot = Stage(str) | OwnPresence(str)

  // どこから入っているか
  type Door = AtOrigin | AtRelay

  // 置き換えの頼み。by は元の頼み手（検証用の記録。Origin には見えない）
  type Ask = { by: Person, slot: Slot }

  // ── 検証で使う有限の世界 ────────────────────────────

  // 演者 2 人（Ladyland 役と DarkNight 役）と、観客 2 人
  pure val ROLES: Person -> Role = Map(
    "ladyland" -> Performer,
    "darknight" -> Performer,
    "alice" -> Audience("a1"),
    "bob" -> Audience("a2")
  )
  pure val PEOPLE: Set[Person] = ROLES.keys()
  pure val SLOTS: Set[Slot] =
    Set(Stage("light"), Stage("sound"), OwnPresence("a1"), OwnPresence("a2"))
  pure val MAX_REV: int = 3

  // ── 規則（src/auth.rs の Role::can_set）──────────────

  pure def canSet(role: Role, slot: Slot): bool = match role {
    | Performer => true
    | Audience(sub) => match slot {
        | Stage(_) => false
        | OwnPresence(owner) => owner == sub
      }
  }

  // ── 状態 ────────────────────────────────────────────

  // 入っている人と、その入口
  var joined: Person -> Door

  // 中継が受け付けて、上流へ運んでいる途中の頼み
  var upstream: Set[Ask]

  // 正本の要素ごとの rev
  var revs: Slot -> int

  // 検証用の記録: Origin で確定した置き換え
  var confirmed: Set[Ask]

  // ── 操作 ────────────────────────────────────────────

  action init = all {
    joined' = Map(),
    upstream' = Set(),
    revs' = SLOTS.mapBy(_ => 0),
    confirmed' = Set(),
  }

  action join(p: Person, door: Door): bool = all {
    not(joined.keys().contains(p)),
    joined' = joined.put(p, door),
    upstream' = upstream,
    revs' = revs,
    confirmed' = confirmed,
  }

  // Origin の入口。asRole は、Origin から見える頼み手のロール
  action confirm(asRole: Role, ask: Ask): bool = all {
    not(CHECK_ORIGIN) or canSet(asRole, ask.slot),
    revs.get(ask.slot) < MAX_REV,
    revs' = revs.setBy(ask.slot, r => r + 1),
    confirmed' = confirmed.union(Set(ask)),
    joined' = joined,
  }

  // 直結の人が頼む。Origin がその人のロールで検査して確定する（断られる頼みは起きない操作になる）
  action askOrigin(p: Person, slot: Slot): bool = all {
    joined.keys().contains(p),
    joined.get(p) == AtOrigin,
    confirm(ROLES.get(p), { by: p, slot: slot }),
    upstream' = upstream,
  }

  // 中継を通して入っている人が頼む。中継の入口で検査し、通れば上流へ運び始める
  action askRelay(p: Person, slot: Slot): bool = all {
    joined.keys().contains(p),
    joined.get(p) == AtRelay,
    not(CHECK_RELAY) or canSet(ROLES.get(p), slot),
    upstream' = upstream.union(Set({ by: p, slot: slot })),
    joined' = joined,
    revs' = revs,
    confirmed' = confirmed,
  }

  // 中継が運んだ頼みが Origin に届く。Origin から見える頼み手は、Performer の中継
  action carry(ask: Ask): bool = all {
    upstream.contains(ask),
    confirm(Performer, ask),
    upstream' = upstream.exclude(Set(ask)),
  }

  action step = {
    nondet p = PEOPLE.oneOf()
    nondet door = Set(AtOrigin, AtRelay).oneOf()
    nondet slot = SLOTS.oneOf()
    any {
      join(p, door),
      askOrigin(p, slot),
      askRelay(p, slot),
      all { upstream != Set(), nondet ask = upstream.oneOf() carry(ask) },
    }
  }

  // ── 守られるべきこと ────────────────────────────────

  // 観客の頼みで、ステージ要素が書き換わることはない
  val stageProtected: bool = confirmed.forall(ask => match ROLES.get(ask.by) {
    | Performer => true
    | Audience(_) => match ask.slot {
        | Stage(_) => false
        | OwnPresence(_) => true
      }
  })

  // 観客の頼みで、ほかの観客の個別要素が書き換わることはない
  val presenceIsolated: bool = confirmed.forall(ask => match ROLES.get(ask.by) {
    | Performer => true
    | Audience(sub) => match ask.slot {
        | Stage(_) => true
        | OwnPresence(owner) => owner == sub
      }
  })

  // 頼み手に許されない頼みは、中継から上流へ出ていかない
  val relayStopsForbidden: bool =
    upstream.forall(ask => canSet(ROLES.get(ask.by), ask.slot))

  // ── どの組み合わせでも通る場面 ──────────────────────

  // 演者は何人でも同時に入れて、直結でも中継を通しても、どの要素も置き換えられる
  run performersSetAnythingTest =
    init
      .then(join("ladyland", AtOrigin))
      .then(join("darknight", AtRelay))
      .then(askOrigin("ladyland", Stage("light")))
      .then(askOrigin("ladyland", OwnPresence("a1")))
      .then(askRelay("darknight", Stage("light")))
      .then(carry({ by: "darknight", slot: Stage("light") }))
      .expect(and { revs.get(Stage("light")) == 2, revs.get(OwnPresence("a1")) == 1 })

  // 観客は、直結でも中継を通しても、自分の個別要素を置き換えられる
  run audienceSetsOwnPresenceTest =
    init
      .then(join("alice", AtOrigin))
      .then(join("bob", AtRelay))
      .then(askOrigin("alice", OwnPresence("a1")))
      .then(askRelay("bob", OwnPresence("a2")))
      .then(carry({ by: "bob", slot: OwnPresence("a2") }))
      .expect(and { revs.get(OwnPresence("a1")) == 1, revs.get(OwnPresence("a2")) == 1 })

  // 入っていない人は頼めない
  run askWithoutJoinFailsTest = init.then(askOrigin("ladyland", Stage("light"))).fail()
}

// ── 入口の検査あり（実装が選んだもの）──────────────────
module enforced {
  import auth(CHECK_ORIGIN = true, CHECK_RELAY = true).*

  run audienceStageIsForbiddenAtOriginTest =
    init.then(join("alice", AtOrigin)).then(askOrigin("alice", Stage("light"))).fail()

  run audienceOtherPresenceIsForbiddenAtOriginTest =
    init.then(join("alice", AtOrigin)).then(askOrigin("alice", OwnPresence("a2"))).fail()

  run audienceStageIsForbiddenAtRelayTest =
    init.then(join("alice", AtRelay)).then(askRelay("alice", Stage("light"))).fail()

  run audienceOtherPresenceIsForbiddenAtRelayTest =
    init.then(join("alice", AtRelay)).then(askRelay("alice", OwnPresence("a2"))).fail()
}

// ── 比較用: 中継が検査しない ────────────────────────────
module naiveRelay {
  import auth(CHECK_ORIGIN = true, CHECK_RELAY = false).*

  // Origin が検査していても、中継の Performer の資格で観客の頼みが通ってしまう
  run audienceBorrowsRelayRoleTest =
    init
      .then(join("alice", AtRelay))
      .then(askRelay("alice", Stage("light")))
      .then(carry({ by: "alice", slot: Stage("light") }))
      .expect(and { revs.get(Stage("light")) == 1, not(stageProtected) })
}

// ── 比較用: Origin が検査しない ─────────────────────────
module naiveOrigin {
  import auth(CHECK_ORIGIN = false, CHECK_RELAY = true).*

  run audienceSetsStageDirectlyTest =
    init
      .then(join("alice", AtOrigin))
      .then(askOrigin("alice", Stage("light")))
      .expect(not(stageProtected))
}
