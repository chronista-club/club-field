//! club-field — Chronista Club の field を動かすプログラム。
//!
//! 仕様: `docs/spec/01-field.md`
//! モデル: `docs/model/field.qnt`（配達）・`docs/model/auth.qnt`（認可とロール）
//! 設計: `docs/design/01-field-program.md`
//!
//! 層は 2 つ（と、常駐の道具）:
//! - [`sync`]: Origin ↔ Slave の同期と、その QUIC の運び方・中継。field を知らない汎用の部品で、
//!   club-unison の `unison::sync` をそのまま使う（`field::sync` はその別名）
//! - field: [`core`] / [`runtime`] / [`relay`] / [`host`] / [`protocol`] / [`client`]。
//!   名札（持ち主・名前・場所）と入れ物、field の入口（presence / feed）だけを持ち、`sync` を使う
//! - [`auth`]: 入場の認可（`join_token` の検証）とロール。presence の `Join` と `Set` が使う
//! - [`quota`][]: 観客の要素（`presence.<sub>.*`）の大きさと数の上限、出ていったときの片付けの台帳
//! - [`service`]: 常駐（`field up -d` / `ps` / `down` / `remove`）の置き場と launchd の LaunchAgent

pub mod auth;
pub mod client;
pub mod core;
pub mod host;
pub mod protocol;
pub mod quota;
pub mod relay;
pub mod runtime;
pub mod service;

pub use unison::sync;
