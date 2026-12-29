//! 観客の割り当て（クォータ）。観客が `presence.<sub>.<rest>` に置けるものの大きさと数を抑え、
//! 出ていったときに片付ける要素を覚えておく。IO は持たない。
//!
//! 守るのは「観客の頼みで、`Join` の応答（要素全部の状態）が 1 フレームに収まらなくなることはない」。
//!
//! 数えるのは入口（field、または中継）ごと。中継は演者の資格で上流に入るので、上流からは下流の観客が
//! 見えない。だから中継の入口でも、同じ決まりで数えて片付ける。
//!
//! 同期の層（`unison::sync`）には要素を消す操作が無い。片付けは、値を `null` で置き換えることで行う。
//! `null` の観客の要素は、`Join` の応答には載せない（[`crate::core::FieldSnapshot::new`]）。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use bytes::Bytes;
use serde_json::Value;

use crate::sync::{SlotState, Snapshot};

/// 要素の名前の長さ（バイト）
pub const MAX_SLOT_NAME_BYTES: usize = 128;
/// 要素 1 つの値の大きさ（バイト）。届いた形でも、詰めた JSON にした形でも超えない
pub const MAX_PAYLOAD_BYTES: usize = 16 * 1024;
/// 値の入れ子（配列・オブジェクト）の深さ。serde_json が読めるのは 128 段までで、`Join` の応答では
/// 値がさらに内側に入る。ぎりぎりまで許すと、入る側が応答を読めなくなる
pub const MAX_PAYLOAD_DEPTH: usize = 32;
/// 1 人（`sub`）が同時に置ける要素の数
pub const MAX_SLOTS_PER_SUB: usize = 16;
/// 1 人（`sub`）が使える名前の数。空にした（`null`）ものも数える。
/// 空にした要素も rev を保つために残るので、名前を変え続けて溜められないようにする
pub const MAX_NAMES_PER_SUB: usize = 64;
/// 観客の要素全部を合わせた大きさ（`Join` の応答での見積もり）。1 フレームの上限 8 MiB の半分
pub const MAX_PRESENCE_BYTES: usize = 4 * 1024 * 1024;

/// 大きさを数える刻み。同じくらいの大きさの上書きで、全体を数え直さないため
const COST_STEP: usize = 256;
/// `"":{"rev":18446744073709551615,"value":},` より大きい
const ENTRY_OVERHEAD: usize = 64;

pub(crate) const BAD_REQUEST: &str = "bad_request";
pub(crate) const QUOTA_EXCEEDED: &str = "quota_exceeded";

const PRESENCE: &str = "presence.";
const EMPTY: &[u8] = b"null";

/// 片付けた要素に置く値
pub(crate) fn empty_payload() -> Bytes {
    Bytes::from_static(EMPTY)
}

/// 観客の要素（`presence.<sub>.<rest>`）の `<sub>`
pub(crate) fn presence_owner(slot: &str) -> Option<&str> {
    let (sub, rest) = slot.strip_prefix(PRESENCE)?.split_once('.')?;
    (!sub.is_empty() && !rest.is_empty()).then_some(sub)
}

/// 片付いた（空の）観客の要素か
pub(crate) fn is_vacant(slot: &str, state: &SlotState) -> bool {
    state.payload == EMPTY && presence_owner(slot).is_some()
}

/// 観客の値を確かめ、詰めた JSON にして返す（詰め直すと膨らむ JSON もあるので、その後でも測る）
pub(crate) fn check_payload(slot: &str, payload: &[u8]) -> Result<Bytes, &'static str> {
    if slot.len() > MAX_SLOT_NAME_BYTES {
        return Err(BAD_REQUEST);
    }
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(QUOTA_EXCEEDED);
    }
    let value: Value = serde_json::from_slice(payload).map_err(|_| BAD_REQUEST)?;
    if depth(&value) > MAX_PAYLOAD_DEPTH {
        return Err(BAD_REQUEST);
    }
    let packed = crate::core::json_payload(&value);
    if packed.len() > MAX_PAYLOAD_BYTES {
        return Err(QUOTA_EXCEEDED);
    }
    Ok(packed)
}

/// 入れ子の深さ（配列でもオブジェクトでもなければ 0）。読めた値なので 128 段を超えない
fn depth(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1 + items.iter().map(depth).max().unwrap_or(0),
        Value::Object(items) => 1 + items.values().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// `Join` の応答で占める大きさの見積もり。空なら 0
fn cost(slot: &str, payload: &[u8]) -> usize {
    if payload == EMPTY {
        return 0;
    }
    // 制御文字は `\u0001` の形に膨らむ
    let name = Value::from(slot).to_string().len();
    (name + payload.len() + ENTRY_OVERHEAD).next_multiple_of(COST_STEP)
}

/// 入口 1 つの、観客の台帳
#[derive(Default)]
pub(crate) struct Ledger {
    subs: HashMap<String, Guest>,
}

/// 観客 1 人（`sub`）
#[derive(Default)]
struct Guest {
    /// 入っているセッション（タブ）の数
    sessions: usize,
    /// この入口から置いた要素と、その大きさ（空なら 0）
    slots: BTreeMap<String, usize>,
    /// 頼みと片付けを 1 つずつ運ぶための順番（中継だけが使う）
    turn: Arc<tokio::sync::Mutex<()>>,
}

impl Ledger {
    pub fn enter(&mut self, sub: &str) {
        self.subs.entry(sub.to_owned()).or_default().sessions += 1;
    }

    /// 出ていく。その人の最後のセッションなら `true`（片付けどき）
    pub fn leave(&mut self, sub: &str) -> bool {
        let Some(guest) = self.subs.get_mut(sub) else {
            return false;
        };
        guest.sessions = guest.sessions.saturating_sub(1);
        guest.sessions == 0
    }

    pub fn is_present(&self, sub: &str) -> bool {
        self.subs.get(sub).is_some_and(|guest| guest.sessions > 0)
    }

    pub fn turn(&self, sub: &str) -> Option<Arc<tokio::sync::Mutex<()>>> {
        Some(self.subs.get(sub)?.turn.clone())
    }

    pub fn subs(&self) -> Vec<String> {
        self.subs.keys().cloned().collect()
    }

    /// この入口から置いて、まだ空になっていない要素
    pub fn held(&self, sub: &str) -> Vec<String> {
        let slots = self.subs.get(sub).into_iter().flat_map(|g| &g.slots);
        slots
            .filter(|(_, cost)| **cost > 0)
            .map(|(slot, _)| slot.clone())
            .collect()
    }

    /// 空にした
    pub fn vacate(&mut self, sub: &str, slot: &str) {
        if let Some(cost) = self.subs.get_mut(sub).and_then(|g| g.slots.get_mut(slot)) {
            *cost = 0;
        }
    }

    /// 入っておらず、片付けも済んだ人を忘れる
    pub fn forget(&mut self, sub: &str) {
        if !self.is_present(sub) && self.held(sub).is_empty() {
            self.subs.remove(sub);
        }
    }

    /// 置いてよければ、場所を取る。返すのは取る前の様子（断られたら [`Ledger::restore`] に渡す）。
    /// `state` は要素全部の今の状態（空のものも含む）で、新しく取る・広げるときだけ読む
    pub fn reserve(
        &mut self,
        sub: &str,
        slot: &str,
        payload: &[u8],
        state: impl FnOnce() -> Snapshot,
    ) -> Result<Option<usize>, &'static str> {
        let wanted = cost(slot, payload);
        let before = self
            .subs
            .get(sub)
            .and_then(|guest| guest.slots.get(slot))
            .copied();
        if before.is_none_or(|before| wanted > before) {
            self.check_room(sub, slot, wanted, &state())?;
        }
        let guest = self.subs.entry(sub.to_owned()).or_default();
        guest.slots.insert(slot.to_owned(), wanted);
        Ok(before)
    }

    /// 取った場所を、取る前に戻す
    pub fn restore(&mut self, sub: &str, slot: &str, before: Option<usize>) {
        if let Some(guest) = self.subs.get_mut(sub) {
            match before {
                Some(cost) => guest.slots.insert(slot.to_owned(), cost),
                None => guest.slots.remove(slot),
            };
        }
    }

    fn check_room(
        &self,
        sub: &str,
        slot: &str,
        wanted: usize,
        state: &Snapshot,
    ) -> Result<(), &'static str> {
        // ほかの入口から置かれたものは状態に、まだ運んでいる途中のものは台帳にある。大きいほうで数える
        let mut costs: BTreeMap<&str, usize> = state
            .slots
            .range(PRESENCE.to_owned()..)
            .take_while(|(name, _)| name.starts_with(PRESENCE))
            .filter(|(name, _)| presence_owner(name).is_some())
            .map(|(name, state)| (name.as_str(), cost(name, &state.payload)))
            .collect();
        for (name, held) in self.subs.values().flat_map(|guest| &guest.slots) {
            let known = costs.entry(name).or_default();
            *known = (*known).max(*held);
        }

        let own: BTreeSet<&str> = costs
            .keys()
            .copied()
            .filter(|name| presence_owner(name) == Some(sub))
            .collect();
        if !own.contains(slot) && own.len() >= MAX_NAMES_PER_SUB {
            return Err(QUOTA_EXCEEDED);
        }
        if wanted == 0 {
            return Ok(());
        }
        let others = own
            .iter()
            .filter(|name| **name != slot && costs[**name] > 0)
            .count();
        let is_live = costs.get(slot).is_some_and(|cost| *cost > 0);
        if !is_live && others >= MAX_SLOTS_PER_SUB {
            return Err(QUOTA_EXCEEDED);
        }
        costs.insert(slot, wanted);
        if costs.values().sum::<usize>() > MAX_PRESENCE_BYTES {
            return Err(QUOTA_EXCEEDED);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUB: &str = "a1";

    fn slot(rest: impl std::fmt::Display) -> String {
        format!("presence.{SUB}.{rest}")
    }

    fn empty() -> Snapshot {
        Snapshot::default()
    }

    #[test]
    fn payload_is_packed_and_bounded() {
        let name = slot("x");
        assert_eq!(
            check_payload(&name, b" { \"b\" : 1 } ").unwrap(),
            &b"{\"b\":1}"[..]
        );
        let full = format!("\"{}\"", "x".repeat(MAX_PAYLOAD_BYTES - 2));
        assert!(check_payload(&name, full.as_bytes()).is_ok());
        let over = format!("\"{}\"", "x".repeat(MAX_PAYLOAD_BYTES - 1));
        assert_eq!(check_payload(&name, over.as_bytes()), Err(QUOTA_EXCEEDED));
        for broken in [&b""[..], b"\xff", b"{", b"\"\xff\"", b"1 2"] {
            assert_eq!(check_payload(&name, broken), Err(BAD_REQUEST));
        }
        let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert!(check_payload(&name, nested(MAX_PAYLOAD_DEPTH).as_bytes()).is_ok());
        let deep = nested(MAX_PAYLOAD_DEPTH + 1);
        assert_eq!(check_payload(&name, deep.as_bytes()), Err(BAD_REQUEST));
        let mixed = format!("{{\"a\":{}}}", nested(MAX_PAYLOAD_DEPTH));
        assert_eq!(check_payload(&name, mixed.as_bytes()), Err(BAD_REQUEST));
        let edge = "n".repeat(MAX_SLOT_NAME_BYTES);
        assert!(check_payload(&edge, b"1").is_ok());
        assert_eq!(check_payload(&format!("{edge}n"), b"1"), Err(BAD_REQUEST));
    }

    #[test]
    fn vacant_is_only_for_presence() {
        let null = SlotState::from_bytes(3, empty_payload());
        assert!(is_vacant("presence.a1.x", &null));
        for stage in [
            "light",
            "presence",
            "presence.a1",
            "presence.a1.",
            "presence..x",
        ] {
            assert!(!is_vacant(stage, &null), "{stage}");
        }
        assert!(!is_vacant(
            "presence.a1.x",
            &SlotState::from_bytes(3, &b"0"[..])
        ));
    }

    #[test]
    fn live_slots_and_names_are_limited_per_sub() {
        let mut ledger = Ledger::default();
        ledger.enter(SUB);
        for i in 0..MAX_SLOTS_PER_SUB {
            ledger.reserve(SUB, &slot(i), b"1", empty).unwrap();
        }
        assert_eq!(
            ledger.reserve(SUB, &slot("more"), b"1", empty),
            Err(QUOTA_EXCEEDED)
        );
        ledger.reserve(SUB, &slot(0), b"[1,2]", empty).unwrap();
        // 置いては空にする、を繰り返しても、名前は増え続けない
        let mut made = MAX_SLOTS_PER_SUB;
        ledger.vacate(SUB, &slot(0));
        while ledger.reserve(SUB, &slot(made), b"1", empty).is_ok() {
            ledger.vacate(SUB, &slot(made));
            made += 1;
        }
        assert_eq!(made, MAX_NAMES_PER_SUB);
        // 使ったことのある名前なら、また置ける
        ledger.reserve(SUB, &slot(20), b"1", empty).unwrap();
        // ほかの人には関わらない
        ledger.reserve("a2", "presence.a2.x", b"1", empty).unwrap();
    }

    #[test]
    fn slots_from_another_door_count_too() {
        let mut ledger = Ledger::default();
        let mut state = empty();
        for i in 0..MAX_SLOTS_PER_SUB {
            let value = SlotState::from_bytes(1, &b"1"[..]);
            state.slots.insert(slot(i), value);
        }
        let more = ledger.reserve(SUB, &slot("more"), b"1", || state.clone());
        assert_eq!(more, Err(QUOTA_EXCEEDED));
        // すでにある要素の上書きは通る
        ledger.reserve(SUB, &slot(0), b"2", || state).unwrap();
    }

    #[test]
    fn last_leave_and_restore() {
        let mut ledger = Ledger::default();
        ledger.enter(SUB);
        ledger.enter(SUB);
        assert_eq!(ledger.reserve(SUB, &slot("x"), b"1", empty), Ok(None));
        assert!(!ledger.leave(SUB));
        assert!(ledger.leave(SUB));
        // 片付けが済むまでは覚えている
        ledger.forget(SUB);
        assert_eq!(ledger.held(SUB), [slot("x")]);
        ledger.restore(SUB, &slot("x"), None);
        ledger.forget(SUB);
        assert!(ledger.subs().is_empty());
    }
}
