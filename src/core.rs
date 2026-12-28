//! field そのもの。IO を持たない。
//!
//! `docs/model/field.qnt` のモデルを写したもの。操作と性質の名前は
//! モデルに揃えてある（テストの名前は、モデルの場面の確かめと同じ）。
//!
//! 要素（slot）と、その同期は、汎用の [`crate::sync`]（club-unison の `unison::sync`）に任せる。
//! field が持つのは、持ち主・名前・場所という名札と、動いているか、誰が入っているか、だけ。
//!
//! モデルとの対応:
//! - `registry` の 1 件        → [`Field`]（要素は中の [`Origin`] が持つ）
//! - `isJoined` / `joined`     → [`Field::visitors`]
//! - `join` / `leave`          → [`Field::join`] / [`Field::leave`]
//! - `setSlot` / `commit`      → [`Field::set_bytes`] / [`Field::set`]（どちらも Origin で確定する。頼みが届く道は protocol）
//! - `stop` / `restart`        → [`Field::stop`] / [`Field::restart`]
//!
//! 知らせが届くまでの道のり（`inflight` / `receive`）と、入った人の手元の Slave はここには無い。
//! それは runtime / protocol と、入ってくる側（client）の仕事。
//!
//! 要素の値の正本はバイト列（[`Bytes`]）。中身が JSON か protobuf（`buffa`）かは、field は問わない。
//! JSON の値（[`Value`]）で置き換える [`Field::set`] は、詰めた JSON のバイト列にして
//! [`Field::set_bytes`] を通る便利な入口。

use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::quota::{self, Ledger};
use crate::sync::{self, Origin, SlotState, SlotUpdate, Subscription};

/// field を指す鍵。持ち主の中で名前は一意
///
/// 正規のアドレスは `@<owner>~<name>`（例: `@mako~studio`）。
/// 持ち主を省いた `~<name>`（例: `~studio`）は手元の field で、`owner` は空（`""`）。
/// `@local` のような予約語は無い。文法は [`FieldKey::parse`]。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FieldKey {
    pub owner: String,
    pub name: String,
}

/// 全角のチルダ（`〜` U+301C、`～` U+FF5E）。日本語入力のまま打たれたものを `~` として読む
const FULLWIDTH_TILDES: [char; 2] = ['\u{301C}', '\u{FF5E}'];

/// アドレス（`~<name>` / `@<owner>~<name>`）として読めない、または鍵として正しくない
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FieldKeyError {
    #[error("アドレスが空")]
    Empty,
    #[error("アドレスに空白が入っている")]
    Whitespace,
    #[error("`#` は Room の記号。field は `~<name>` か `@<owner>~<name>` の形で")]
    RoomHash,
    #[error("`~` が無い（`~<name>` か `@<owner>~<name>` の形で）")]
    MissingTilde,
    #[error("`~` が 2 つ以上ある")]
    ExtraTilde,
    #[error("名前が空")]
    EmptyName,
    #[error("`@` の後の持ち主が空")]
    EmptyOwner,
    #[error("持ち主の前に `@` が無い（`@<owner>~<name>` の形で）")]
    MissingAt,
    #[error("持ち主か名前に `@` が入っている")]
    ExtraAt,
}

impl FieldKey {
    pub fn new(owner: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            name: name.into(),
        }
    }

    /// アドレスを読む: `@<owner>~<name>` → `{ owner, name }`、`~<name>` → `{ owner: "", name }`。
    ///
    /// 全角のチルダ（`〜` / `～`）は `~` として読む。`#` は Room（`@<handle>#<slug>`）の記号なので、
    /// 入っていれば [`FieldKeyError::RoomHash`] で field の形を案内する。
    /// 空・空白入り（前後も含む）・`~` が無い / 2 つ以上・名前が空・`@` の後が空・
    /// 先頭の `@` が無い持ち主・持ち主や名前に余分な `@` も、どれも読まない
    pub fn parse(text: &str) -> Result<Self, FieldKeyError> {
        if text.is_empty() {
            return Err(FieldKeyError::Empty);
        }
        if text.chars().any(char::is_whitespace) {
            return Err(FieldKeyError::Whitespace);
        }
        if text.contains('#') {
            return Err(FieldKeyError::RoomHash);
        }
        let text = text.replace(FULLWIDTH_TILDES, "~");
        let (owner, name) = text.split_once('~').ok_or(FieldKeyError::MissingTilde)?;
        if name.contains('~') {
            return Err(FieldKeyError::ExtraTilde);
        }
        let owner = match owner.strip_prefix('@') {
            Some("") => return Err(FieldKeyError::EmptyOwner),
            Some(owner) => owner,
            None if owner.is_empty() => owner,
            None => return Err(FieldKeyError::MissingAt),
        };
        let key = Self::new(owner, name);
        key.check()?;
        Ok(key)
    }

    /// 鍵として正しいか: 名前が空でなく、持ち主にも名前にも空白 / `#` / `~`（全角も）/ `@` が無い。
    /// 持ち主が空なのは、手元の field（`~<name>`）として正しい。
    /// 正しい鍵は、[`FieldKey::canonical`] を [`FieldKey::parse`] で読むと元に戻る
    pub fn check(&self) -> Result<(), FieldKeyError> {
        let has = |bad: fn(char) -> bool| self.owner.contains(bad) || self.name.contains(bad);
        if has(char::is_whitespace) {
            return Err(FieldKeyError::Whitespace);
        }
        if has(|c| c == '#') {
            return Err(FieldKeyError::RoomHash);
        }
        if has(|c| c == '~' || FULLWIDTH_TILDES.contains(&c)) {
            return Err(FieldKeyError::ExtraTilde);
        }
        if has(|c| c == '@') {
            return Err(FieldKeyError::ExtraAt);
        }
        if self.name.is_empty() {
            return Err(FieldKeyError::EmptyName);
        }
        Ok(())
    }

    /// 正規のアドレス: 持ち主が空なら `~<name>`、それ以外は `@<owner>~<name>`
    pub fn canonical(&self) -> String {
        self.to_string()
    }
}

impl std::str::FromStr for FieldKey {
    type Err = FieldKeyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl std::fmt::Display for FieldKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.owner.is_empty() {
            write!(f, "~{}", self.name)
        } else {
            write!(f, "@{}~{}", self.owner, self.name)
        }
    }
}

/// field が住む場所。生まれた場所に住み続ける
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    Local,
    Cloud,
}

/// 入っている人を見分ける番号（接続ごとに 1 つ）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VisitorId(pub u64);

/// field の名札と代
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldInfo {
    pub owner: String,
    pub name: String,
    pub place: Place,
    /// 何代めか。立ち上がり直すたびに大きくなる
    pub life: u64,
}

/// ある時点の field の状態: 名札と、要素ごとの `(rev, payload)`。`Join` の応答の中身
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldSnapshot {
    pub owner: String,
    pub name: String,
    pub place: Place,
    pub life: u64,
    pub slots: BTreeMap<String, SlotState>,
}

impl FieldSnapshot {
    /// 名札と状態を合わせる。片付いた（`null` の）観客の要素は載せない。
    /// 後でまた置かれたら、続きの rev の変動として届く
    pub fn new(info: FieldInfo, mut state: sync::Snapshot) -> Self {
        debug_assert_eq!(info.life, state.life);
        state
            .slots
            .retain(|slot, state| !quota::is_vacant(slot, state));
        Self {
            owner: info.owner,
            name: info.name,
            place: info.place,
            life: info.life,
            slots: state.slots,
        }
    }

    pub fn info(&self) -> FieldInfo {
        FieldInfo {
            owner: self.owner.clone(),
            name: self.name.clone(),
            place: self.place,
            life: self.life,
        }
    }

    /// 名札を外した、同期の層の状態
    pub fn into_sync(self) -> sync::Snapshot {
        sync::Snapshot {
            life: self.life,
            slots: self.slots,
        }
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum FieldError {
    #[error("field は止まっている")]
    Stopped,
    #[error("field はすでに動いている")]
    AlreadyRunning,
    #[error("すでに入っている")]
    AlreadyJoined,
    #[error("入っていない")]
    NotJoined,
    #[error("要素の名前が空")]
    EmptySlotName,
    /// 観客の頼みが決まりに合わない。中身は `SetReply` の error
    #[error("観客の頼みを断った: {0}")]
    AudienceRefused(&'static str),
    #[error("代は前より大きくなければならない（前 {previous}、今回 {given}）")]
    LifeNotNewer { previous: u64, given: u64 },
    #[error("field の鍵が正しくない（{key}）: {error}")]
    InvalidKey { key: FieldKey, error: FieldKeyError },
}

/// JSON の値を、要素の値（バイト列）にする。詰めた JSON で、`unison::sync` の `set(Value)` と同じ形
pub(crate) fn json_payload(value: &Value) -> Bytes {
    Bytes::from(value.to_string())
}

/// field 1 つ
pub struct Field {
    key: FieldKey,
    place: Place,
    /// 要素（正本）と代
    origin: Origin,
    running: bool,
    visitors: BTreeSet<VisitorId>,
    /// 入っている人のうち、観客とその `sub`
    audience: BTreeMap<VisitorId, String>,
    ledger: Ledger,
}

impl Field {
    /// 持つ: field を作る。作った時点で動いている。要素はまだ空。
    /// 鍵が正しくない（名前が空など。[`FieldKey::check`]）なら作らない
    pub fn try_new(key: FieldKey, place: Place, life: u64) -> Result<Self, FieldError> {
        if let Err(error) = key.check() {
            return Err(FieldError::InvalidKey { key, error });
        }
        Ok(Self {
            key,
            place,
            origin: Origin::new(life),
            running: true,
            visitors: BTreeSet::new(),
            audience: BTreeMap::new(),
            ledger: Ledger::default(),
        })
    }

    /// 持つ: [`Field::try_new`] と同じ。鍵が正しいと分かっているとき用
    ///
    /// # Panics
    ///
    /// 鍵が正しくない（名前が空など）とき。外から来た鍵は [`Field::try_new`] で作る
    pub fn new(key: FieldKey, place: Place, life: u64) -> Self {
        Self::try_new(key, place, life).unwrap_or_else(|error| panic!("{error}"))
    }

    pub fn key(&self) -> &FieldKey {
        &self.key
    }

    pub fn place(&self) -> Place {
        self.place
    }

    pub fn life(&self) -> u64 {
        self.origin.life()
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    /// 入っている人
    pub fn visitors(&self) -> &BTreeSet<VisitorId> {
        &self.visitors
    }

    pub fn info(&self) -> FieldInfo {
        FieldInfo {
            owner: self.key.owner.clone(),
            name: self.key.name.clone(),
            place: self.place,
            life: self.life(),
        }
    }

    pub fn snapshot(&self) -> FieldSnapshot {
        FieldSnapshot::new(self.info(), self.origin.snapshot())
    }

    /// ある要素の今の値（バイト列は複製せず、共有する）
    pub fn get(&self, slot: &str) -> Option<SlotState> {
        self.origin.get(slot)
    }

    /// ある要素の今の値を、正本を借りたまま読む（[`SlotState::decode_view`] と組めば写さずに読める）
    pub fn with_slot<R>(&self, slot: &str, read: impl FnOnce(&SlotState) -> R) -> Option<R> {
        self.origin.with_slot(slot, read)
    }

    /// 入る: その時点の状態と、以後の変動の購読を受け取る
    pub fn join(
        &mut self,
        visitor: VisitorId,
    ) -> Result<(FieldSnapshot, Subscription), FieldError> {
        if !self.running {
            return Err(FieldError::Stopped);
        }
        if !self.visitors.insert(visitor) {
            return Err(FieldError::AlreadyJoined);
        }
        let (state, subscription) = self.origin.subscribe();
        Ok((FieldSnapshot::new(self.info(), state), subscription))
    }

    /// 観客として入る。置き換えは [`Field::set_as_audience`] で頼む
    pub fn join_as_audience(
        &mut self,
        visitor: VisitorId,
        sub: &str,
    ) -> Result<(FieldSnapshot, Subscription), FieldError> {
        let joined = self.join(visitor)?;
        self.audience.insert(visitor, sub.to_owned());
        self.ledger.enter(sub);
        Ok(joined)
    }

    /// 入らずに見る: 以後の変動の購読（持ち主の手元の表示など。入っている人には数えない）
    pub fn observe(&self) -> Subscription {
        self.origin.subscribe().1
    }

    /// 出ていく。観客の最後のセッションなら、その人が置いた要素を片付ける（`null` にする）
    pub fn leave(&mut self, visitor: VisitorId) -> Result<(), FieldError> {
        if !self.visitors.remove(&visitor) {
            return Err(FieldError::NotJoined);
        }
        if let Some(sub) = self.audience.remove(&visitor)
            && self.ledger.leave(&sub)
        {
            for slot in self.ledger.held(&sub) {
                let vacant = |state: &SlotState| quota::is_vacant(&slot, state);
                if self.with_slot(&slot, vacant) == Some(false) {
                    self.set_bytes(&slot, quota::empty_payload())?;
                }
                self.ledger.vacate(&sub, &slot);
            }
            self.ledger.forget(&sub);
        }
        Ok(())
    }

    /// 観客が置き換える: 割り当て（[`crate::quota`]）に収まる JSON だけを、詰めた形で確定する。
    /// 要素が自分のものか（[`crate::auth::Role::can_set`]）は、入口が先に確かめている
    pub fn set_as_audience(
        &mut self,
        visitor: VisitorId,
        slot: &str,
        payload: &[u8],
    ) -> Result<SlotUpdate, FieldError> {
        if !self.running {
            return Err(FieldError::Stopped);
        }
        // 出ていった後に届いた頼みは確定しない（片付けた後に残るため）
        let sub = self.audience.get(&visitor).ok_or(FieldError::NotJoined)?;
        let payload = quota::check_payload(slot, payload).map_err(FieldError::AudienceRefused)?;
        self.ledger
            .reserve(sub, slot, &payload, || self.origin.snapshot())
            .map_err(FieldError::AudienceRefused)?;
        self.set_bytes(slot, payload)
    }

    /// 置き換える: 要素の値（バイト列）を置き換えて確定する（その要素の rev が 1 つ進む）。
    /// 持ち主が直接置き換えるときも、入っている人から頼まれたときも、ここを通る。
    /// バイト列は写さず、そのまま正本にする。
    ///
    /// 中身は問わないが、presence（JSON の道）を通った写しと同じ rev でバイト列を揃えるには、
    /// [`Field::set`] が作る形（詰めた JSON）にする。JSON でない値や詰めていない JSON は、
    /// 後から入った人の写しでは別のバイト列になる（設計の D18）
    pub fn set_bytes(
        &mut self,
        slot: &str,
        payload: impl Into<Bytes>,
    ) -> Result<SlotUpdate, FieldError> {
        if !self.running {
            return Err(FieldError::Stopped);
        }
        if slot.is_empty() {
            return Err(FieldError::EmptySlotName);
        }
        self.origin
            .set_bytes(slot, payload)
            .map_err(|_| FieldError::Stopped)
    }

    /// 置き換える: JSON の値で（[`Field::set_bytes`] の便利な入口）
    pub fn set(&mut self, slot: &str, value: Value) -> Result<SlotUpdate, FieldError> {
        self.set_bytes(slot, json_payload(&value))
    }

    /// 止まる: 入っていた人は全員外れる（購読は、残りの変動を受け取ったあとに終わる）
    pub fn stop(&mut self) -> Result<(), FieldError> {
        if !self.running {
            return Err(FieldError::Stopped);
        }
        self.running = false;
        self.visitors.clear();
        self.audience.clear();
        self.ledger = Ledger::default();
        self.origin.close();
        Ok(())
    }

    /// 立ち上がり直す: 同じ field が、次の代として動き出す。要素は空から
    pub fn restart(&mut self, life: u64) -> Result<(), FieldError> {
        if self.running {
            return Err(FieldError::AlreadyRunning);
        }
        if life <= self.life() {
            return Err(FieldError::LifeNotNewer {
                previous: self.life(),
                given: life,
            });
        }
        self.origin = Origin::new(life);
        self.running = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! 名前は `docs/model/field.qnt` の場面の確かめと同じ。
    //! 複数の field にまたがる場面は host.rs のテストにある。

    use serde_json::json;

    use super::*;
    use crate::sync::{SetRequest, proto};

    fn mako_studio() -> Field {
        Field::new(FieldKey::new("mako", "studio"), Place::Local, 1)
    }

    fn state(rev: u64, value: Value) -> SlotState {
        SlotState::from_json(rev, &value)
    }

    /// JSON でないバイト列（protobuf の varint の形）
    const RAW: &[u8] = &[0x08, 0x96, 0x01];

    const V1: VisitorId = VisitorId(1);
    const V2: VisitorId = VisitorId(2);

    // ── アドレス（`~<name>` / `@<owner>~<name>`） ────────────────

    #[test]
    fn parse_owned_address() {
        let key = FieldKey::parse("@anycreative~anycreative-hq").unwrap();
        assert_eq!(key, FieldKey::new("anycreative", "anycreative-hq"));
        assert_eq!(key.canonical(), "@anycreative~anycreative-hq");
        assert_eq!(
            "@mako~studio".parse::<FieldKey>(),
            Ok(FieldKey::new("mako", "studio"))
        );
    }

    #[test]
    fn parse_local_shorthand() {
        let key = FieldKey::parse("~studio").unwrap();
        assert_eq!(key, FieldKey::new("", "studio"));
        assert_eq!(key.canonical(), "~studio");
        assert_eq!(key.to_string(), "~studio");
    }

    #[test]
    fn parse_rejects_malformed_addresses() {
        use FieldKeyError::*;
        let cases = [
            ("", Empty),
            ("studio", MissingTilde),
            ("@local", MissingTilde),
            ("@mako", MissingTilde),
            ("@a~b~c", ExtraTilde),
            ("~~studio", ExtraTilde),
            ("@~a~b", ExtraTilde),
            ("mako~a~b", ExtraTilde),
            // 全角のチルダも `~` として数える
            ("~~hq", ExtraTilde),
            ("~〜hq", ExtraTilde),
            ("〜～hq", ExtraTilde),
            ("〜〜hq", ExtraTilde),
            ("@mako~a～b", ExtraTilde),
            ("〜", EmptyName),
            ("@～hq", EmptyOwner),
            ("mako〜hq", MissingAt),
            ("~", EmptyName),
            ("@mako~", EmptyName),
            ("@~foo", EmptyOwner),
            ("@~", EmptyOwner),
            ("mako~studio", MissingAt),
            ("anycreative~studio", MissingAt),
            (" ~studio", Whitespace),
            ("~studio ", Whitespace),
            ("  ~studio \n", Whitespace),
            ("@any creative~hq", Whitespace),
            ("@anycreative~hq room", Whitespace),
            ("~stu\tdio", Whitespace),
            ("@@mako~studio", ExtraAt),
            ("@@anycreative~hq", ExtraAt),
            ("@ma@ko~studio", ExtraAt),
            ("@mako~st@udio", ExtraAt),
            ("~st@udio", ExtraAt),
            ("~@studio", ExtraAt),
        ];
        for (text, error) in cases {
            assert_eq!(FieldKey::parse(text), Err(error), "{text:?}");
            assert_eq!(text.parse::<FieldKey>(), Err(error), "{text:?}");
        }
    }

    #[test]
    fn parse_normalizes_fullwidth_tildes() {
        // U+301C（〜）と U+FF5E（～）は半角 `~` として読み、書き出すときは半角になる
        for text in ["\u{301C}hq", "\u{FF5E}hq"] {
            let key = FieldKey::parse(text).unwrap();
            assert_eq!(key, FieldKey::new("", "hq"), "{text:?}");
            assert_eq!(key.canonical(), "~hq");
        }
        for text in [
            "@chronista\u{301C}party20270707",
            "@chronista\u{FF5E}party20270707",
        ] {
            let key = FieldKey::parse(text).unwrap();
            assert_eq!(key, FieldKey::new("chronista", "party20270707"), "{text:?}");
            assert_eq!(key.canonical(), "@chronista~party20270707");
        }
    }

    #[test]
    fn parse_refuses_room_addresses() {
        // `#` は Room の記号。ほかの誤りより先に案内する（空と空白だけは先に断る）
        for text in [
            "#",
            "#hq",
            "@mako#hq",
            "mako#hq",
            "~st#udio",
            "@mako~st#udio",
            "@ma#ko~studio",
            "#a#b",
            "@@mako#hq",
            "~~a#b",
            "〜a#b",
        ] {
            assert_eq!(
                FieldKey::parse(text),
                Err(FieldKeyError::RoomHash),
                "{text:?}"
            );
        }
        assert_eq!(FieldKey::parse(" #hq"), Err(FieldKeyError::Whitespace));
        assert_eq!(
            FieldKeyError::RoomHash.to_string(),
            "`#` は Room の記号。field は `~<name>` か `@<owner>~<name>` の形で"
        );
    }

    #[test]
    fn canonical_parses_back() {
        for key in [
            FieldKey::new("", "studio"),
            FieldKey::new("mako", "studio"),
            FieldKey::new("anycreative", "anycreative-hq"),
            FieldKey::new("waki", "ライブ"),
        ] {
            assert_eq!(key.check(), Ok(()));
            assert_eq!(FieldKey::parse(&key.canonical()), Ok(key.clone()));
        }
    }

    #[test]
    fn check_rejects_keys_that_cannot_be_addressed() {
        use FieldKeyError::*;
        assert_eq!(FieldKey::new("mako", "").check(), Err(EmptyName));
        assert_eq!(FieldKey::new("", "").check(), Err(EmptyName));
        assert_eq!(FieldKey::new("@mako", "studio").check(), Err(ExtraAt));
        assert_eq!(FieldKey::new("mako", "a#b").check(), Err(RoomHash));
        assert_eq!(FieldKey::new("ma#ko", "a").check(), Err(RoomHash));
        for tilde in ['~', '\u{301C}', '\u{FF5E}'] {
            assert_eq!(
                FieldKey::new("mako", format!("a{tilde}b")).check(),
                Err(ExtraTilde)
            );
            assert_eq!(
                FieldKey::new(format!("ma{tilde}ko"), "studio").check(),
                Err(ExtraTilde)
            );
        }
        // `#` の案内は、もう片方にあるほかの誤りより先（parse と同じ順）
        assert_eq!(FieldKey::new("@mako", "a#b").check(), Err(RoomHash));
        assert_eq!(FieldKey::new("ma ko", "studio").check(), Err(Whitespace));
    }

    #[test]
    fn field_needs_a_name() {
        let key = FieldKey::new("mako", "");
        assert!(matches!(
            Field::try_new(key.clone(), Place::Local, 1),
            Err(FieldError::InvalidKey { key: k, error: FieldKeyError::EmptyName }) if k == key
        ));
        // 持ち主が空なのは手元の field（`~studio`）として作れる
        let local = Field::try_new(FieldKey::new("", "studio"), Place::Local, 1).unwrap();
        assert_eq!(local.key().canonical(), "~studio");
    }

    #[test]
    #[should_panic(expected = "名前が空")]
    fn field_new_panics_without_a_name() {
        Field::new(FieldKey::new("mako", ""), Place::Local, 1);
    }

    #[test]
    fn set_advances_with_nobody() {
        let mut field = mako_studio();
        field.set("light", json!(1)).unwrap();
        field.set("light", json!(2)).unwrap();
        let update = field.set("camera", json!(1)).unwrap();
        assert_eq!(field.get("light"), Some(state(2, json!(2))));
        assert_eq!(update.rev, 1);
        assert!(field.visitors().is_empty());
    }

    #[test]
    fn set_bytes_keeps_payload_as_is() {
        let mut field = mako_studio();
        field.set("light", json!(1)).unwrap();
        // JSON でないバイト列も、そのまま正本になる。rev は set と同じ列で進む
        let update = field.set_bytes("light", RAW).unwrap();
        assert_eq!((update.rev, update.as_bytes()), (2, RAW));
        assert_eq!(field.get("light"), Some(SlotState::from_bytes(2, RAW)));
    }

    #[test]
    fn set_bytes_follows_set_rules() {
        let mut field = mako_studio();
        assert_eq!(field.set_bytes("", RAW), Err(FieldError::EmptySlotName));
        field.stop().unwrap();
        assert_eq!(field.set_bytes("light", RAW), Err(FieldError::Stopped));
    }

    #[test]
    fn with_slot_reads_protobuf_in_place() {
        // protobuf の値の例として、unison の wire の型（SlotEntryProto）を借りる
        let message = proto::SlotEntryProto {
            slot: "inner".into(),
            rev: 9,
            payload: vec![1, 2, 3],
            ..Default::default()
        };
        let request = SetRequest::from_proto("mesh", &message);
        let mut field = mako_studio();
        field.set_bytes(&request.slot, request.payload).unwrap();
        // 正本を借りたまま、写さずに読む
        let read = field.with_slot("mesh", |state| {
            let view = state
                .decode_view::<proto::SlotEntryProtoView>()
                .expect("protobuf として読めない");
            (
                state.rev,
                view.slot.to_string(),
                view.rev,
                view.payload.to_vec(),
            )
        });
        assert_eq!(read, Some((1, "inner".to_string(), 9, vec![1, 2, 3])));
        assert_eq!(field.with_slot("camera", |state| state.rev), None);
    }

    #[test]
    fn join_gets_snapshot() {
        let mut field = mako_studio();
        field.set("light", json!(1)).unwrap();
        let (snapshot, _subscription) = field.join(V1).unwrap();
        assert_eq!(snapshot, field.snapshot());
        assert_eq!(
            snapshot,
            FieldSnapshot {
                owner: "mako".into(),
                name: "studio".into(),
                place: Place::Local,
                life: 1,
                slots: BTreeMap::from([("light".into(), state(1, json!(1)))]),
            }
        );
        assert!(field.visitors().contains(&V1));
    }

    #[test]
    fn snapshot_carries_place_and_life() {
        let mut field = Field::new(FieldKey::new("mako", "studio"), Place::Cloud, 7);
        let update = field.set("light", json!(1)).unwrap();
        assert_eq!(update.life, 7);
        let snapshot = field.snapshot();
        assert_eq!((snapshot.place, snapshot.life), (Place::Cloud, 7));
    }

    #[test]
    fn slots_are_independent() {
        let mut field = mako_studio();
        field.set("light", json!(1)).unwrap();
        field.set("camera", json!(2)).unwrap();
        field.set("light", json!(2)).unwrap();
        assert_eq!(field.get("light").unwrap().rev, 2);
        assert_eq!(field.get("camera").unwrap().rev, 1);
    }

    #[test]
    fn leave_stops_delivery() {
        let mut field = mako_studio();
        field.join(V1).unwrap();
        field.join(V2).unwrap();
        field.leave(V1).unwrap();
        assert_eq!(field.visitors().iter().copied().collect::<Vec<_>>(), [V2]);
        // field は動き続ける
        assert!(field.set("light", json!(1)).is_ok());
    }

    #[test]
    fn rejoin_gets_current_snapshot() {
        let mut field = mako_studio();
        field.join(V1).unwrap();
        field.set("light", json!(1)).unwrap();
        field.leave(V1).unwrap();
        field.set("light", json!(2)).unwrap();
        field.set("light", json!(3)).unwrap();
        let (snapshot, _subscription) = field.join(V1).unwrap();
        assert_eq!(snapshot.slots.get("light"), Some(&state(3, json!(3))));
    }

    #[test]
    fn join_twice_fails() {
        let mut field = mako_studio();
        field.join(V1).unwrap();
        assert!(matches!(field.join(V1), Err(FieldError::AlreadyJoined)));
    }

    #[test]
    fn leave_without_join_fails() {
        let mut field = mako_studio();
        assert_eq!(field.leave(V1), Err(FieldError::NotJoined));
    }

    #[test]
    fn empty_slot_name_fails() {
        let mut field = mako_studio();
        assert_eq!(field.set("", json!(1)), Err(FieldError::EmptySlotName));
    }

    #[test]
    fn stop_drops_everyone() {
        let mut field = mako_studio();
        field.join(V1).unwrap();
        field.join(V2).unwrap();
        field.stop().unwrap();
        assert!(field.visitors().is_empty());
        assert!(!field.is_running());
    }

    #[test]
    fn cannot_join_stopped() {
        let mut field = mako_studio();
        field.stop().unwrap();
        assert!(matches!(field.join(V1), Err(FieldError::Stopped)));
    }

    #[test]
    fn cannot_set_stopped() {
        let mut field = mako_studio();
        field.stop().unwrap();
        assert_eq!(field.set("light", json!(1)), Err(FieldError::Stopped));
    }

    #[test]
    fn cannot_stop_stopped() {
        let mut field = mako_studio();
        field.stop().unwrap();
        assert_eq!(field.stop(), Err(FieldError::Stopped));
    }

    #[test]
    fn restart_keeps_identity() {
        let mut field = Field::new(FieldKey::new("mako", "studio"), Place::Cloud, 1);
        field.set("light", json!(1)).unwrap();
        field.set("camera", json!(2)).unwrap();
        field.stop().unwrap();
        field.restart(2).unwrap();
        assert_eq!(field.key(), &FieldKey::new("mako", "studio"));
        assert_eq!(field.place(), Place::Cloud);
        assert_eq!(field.life(), 2);
        assert!(field.snapshot().slots.is_empty());
        assert!(field.is_running());
    }

    #[test]
    fn rejoin_after_restart() {
        let mut field = mako_studio();
        field.join(V1).unwrap();
        field.set("light", json!(1)).unwrap();
        field.stop().unwrap();
        field.restart(2).unwrap();
        let (snapshot, _subscription) = field.join(V1).unwrap();
        assert_eq!(snapshot.life, 2);
        assert!(snapshot.slots.is_empty());
        let update = field.set("light", json!(2)).unwrap();
        assert_eq!((update.life, update.rev), (2, 1));
    }

    #[test]
    fn cannot_restart_running() {
        let mut field = mako_studio();
        assert_eq!(field.restart(2), Err(FieldError::AlreadyRunning));
    }

    #[test]
    fn restart_needs_newer_life() {
        let mut field = Field::new(FieldKey::new("mako", "studio"), Place::Local, 5);
        field.stop().unwrap();
        assert_eq!(
            field.restart(5),
            Err(FieldError::LifeNotNewer {
                previous: 5,
                given: 5
            })
        );
        assert!(!field.is_running());
    }
}
