//! 入場の認可。Chronista Hub が署名した短命の `join_token`（EdDSA の JWT）を、公開鍵（JWKS）だけで確かめる。
//!
//! field は台帳（DB）を持たない。確かめるのは入るとき（`Join`）の 1 回だけで、
//! 結果の [`Role`] を入っている間ずっと使う（入った後にトークンの期限が切れても、外さない）。
//!
//! - [`Role`][]: 何を置き換えられるか。演者は何でも、観客は自分専用の要素 `presence.<sub>.<rest>` だけ
//! - [`JwksStore`][]: 信じる公開鍵の集まり。動かしたまま差し替えられる
//! - [`AuthPolicy`][]: 入口ごとの決まり。鍵を渡していない入口（手元の開発）では、誰でも演者として入れる
//!
//! 入れなかった理由（[`AuthError`]）は field の側のログにだけ残し、相手には `"unauthorized"` としか返さない。

use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use aws_lc_rs::signature::{ED25519, ED25519_PUBLIC_KEY_LEN, UnparsedPublicKey};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::core::FieldKey;

/// `join_token` の宛先（`aud`）
pub const AUDIENCE: &str = "club-field";
/// 時計のずれを許す長さ（秒）
pub const LEEWAY_SECS: i64 = 30;

/// 観客が置き換えられる要素の頭（`presence.<sub>.<rest>`）
const OWN_PRESENCE: &str = "presence.";

/// 入っている人の役。何を置き換えられるかが決まる
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Role {
    /// 演者。どの要素も置き換えられる（同時に何人いてもよい）
    Performer,
    /// 観客。自分専用の要素 `presence.<sub>.<rest>` だけ置き換えられる
    Audience { sub: String },
}

impl Role {
    /// この要素を置き換えてよいか（モデル `docs/model/auth.qnt` の `canSet`）
    pub fn can_set(&self, slot: &str) -> bool {
        match self {
            Role::Performer => !slot.is_empty(),
            Role::Audience { sub } => slot
                .strip_prefix(OWN_PRESENCE)
                .and_then(|own| own.split_once('.'))
                .is_some_and(|(owner, rest)| !sub.is_empty() && owner == sub && !rest.is_empty()),
        }
    }
}

/// トークンに載っている、見せるための名前と色
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct PersonaSummary {
    pub display_name: Option<String>,
    pub color: Option<String>,
}

/// 確かめ終わった `join_token` の中身
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedIdentity {
    pub role: Role,
    pub sub: String,
    /// 入ってよい field（入ろうとした field と同じ）
    pub field: FieldKey,
    /// 期限（UNIX 秒）
    pub exp: i64,
    pub iss: Option<String>,
    pub field_id: Option<String>,
    /// ログインしていない Guest には無い
    pub handle: Option<String>,
    pub persona: Option<PersonaSummary>,
}

/// 入れない理由。文面に、相手が送ってきた中身は入れない（ログに残すため）
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    #[error("join_token が無い")]
    Missing,
    #[error("join_token の形が正しくない")]
    Malformed,
    #[error("署名の方式が EdDSA ではない")]
    Algorithm,
    #[error("理解できない拡張（crit）が付いている")]
    CriticalExtension,
    #[error("合う公開鍵が無い")]
    UnknownKey,
    #[error("kid が無く、公開鍵が複数あるので選べない")]
    AmbiguousKey,
    #[error("署名が合わない")]
    Signature,
    #[error("宛先（aud）が違う")]
    Audience,
    #[error("期限が切れている")]
    Expired,
    #[error("まだ有効になっていない（nbf）")]
    NotYetValid,
    #[error("sub が使えない（空、または `.`・空白・制御文字が入っている）")]
    Subject,
    #[error("別の field のトークン")]
    WrongField,
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: Option<String>,
    crit: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Claims {
    aud: Audiences,
    exp: i64,
    nbf: Option<i64>,
    sub: String,
    field: String,
    role: ClaimedRole,
    iss: Option<String>,
    field_id: Option<String>,
    handle: Option<String>,
    persona: Option<PersonaSummary>,
}

/// `aud` は文字列でも配列でもよい（RFC 7519 4.1.3）
#[derive(Deserialize)]
#[serde(untagged)]
enum Audiences {
    One(String),
    Many(Vec<String>),
}

impl Audiences {
    fn contains(&self, wanted: &str) -> bool {
        match self {
            Audiences::One(aud) => aud == wanted,
            Audiences::Many(auds) => auds.iter().any(|aud| aud == wanted),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ClaimedRole {
    Performer,
    Audience,
}

#[derive(Deserialize)]
struct JwkSet {
    keys: Vec<serde_json::Value>,
}

/// JWK のうち、見る項目だけ
#[derive(Deserialize)]
struct Jwk {
    kty: String,
    crv: Option<String>,
    x: Option<String>,
    kid: Option<String>,
    #[serde(rename = "use")]
    usage: Option<String>,
    alg: Option<String>,
}

#[derive(Clone, Debug)]
struct TrustedKey {
    kid: Option<String>,
    public: [u8; ED25519_PUBLIC_KEY_LEN],
}

impl TrustedKey {
    /// 署名を確かめるための Ed25519 の公開鍵なら読む。ほかの鍵は `None`
    fn read(jwk: serde_json::Value) -> Option<Self> {
        let jwk: Jwk = serde_json::from_value(jwk).ok()?;
        let for_signing = jwk.usage.is_none_or(|usage| usage == "sig")
            && jwk.alg.is_none_or(|alg| alg == "EdDSA");
        if jwk.kty != "OKP" || jwk.crv.as_deref() != Some("Ed25519") || !for_signing {
            return None;
        }
        Some(Self {
            kid: jwk.kid,
            public: URL_SAFE_NO_PAD.decode(jwk.x?).ok()?.try_into().ok()?,
        })
    }
}

/// 信じる公開鍵の集まり（JWK Set、RFC 7517 / RFC 8037）。
/// 複数のタスクから使いながら、[`JwksStore::replace_from_json`] で丸ごと差し替えられる
#[derive(Debug)]
pub struct JwksStore {
    keys: RwLock<Vec<TrustedKey>>,
}

impl JwksStore {
    /// JWK Set の JSON から。Ed25519 でない鍵は飛ばし、使える鍵が 1 つも無ければ失敗する
    pub fn from_json(json: &str) -> anyhow::Result<Self> {
        Ok(Self {
            keys: RwLock::new(read_keys(json)?),
        })
    }

    pub fn from_file(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let path = path.as_ref();
        std::fs::read_to_string(path)
            .map_err(anyhow::Error::from)
            .and_then(|json| Self::from_json(&json))
            .with_context(|| format!("JWKS を読めない: {}", path.display()))
    }

    /// 鍵を丸ごと差し替える（ローテーション）。読めなければ、前の鍵のまま
    pub fn replace_from_json(&self, json: &str) -> anyhow::Result<()> {
        let keys = read_keys(json)?;
        *self.keys.write().unwrap_or_else(|e| e.into_inner()) = keys;
        Ok(())
    }

    /// `token` で、`now`（UNIX 秒）に `key` の field へ入ってよいかを確かめる
    pub fn verify(
        &self,
        token: &str,
        key: &FieldKey,
        now: i64,
    ) -> Result<VerifiedIdentity, AuthError> {
        let (signed, signature) = token.rsplit_once('.').ok_or(AuthError::Malformed)?;
        let (header, payload) = signed.split_once('.').ok_or(AuthError::Malformed)?;
        if payload.contains('.') {
            return Err(AuthError::Malformed);
        }

        let header: Header = decode_json(header)?;
        if header.alg != "EdDSA" {
            return Err(AuthError::Algorithm);
        }
        // 知らない crit は断る決まり（RFC 7515 4.1.11）。知っている拡張は無い
        if header.crit.is_some() {
            return Err(AuthError::CriticalExtension);
        }
        let signature = decode(signature)?;
        self.check_signature(header.kid.as_deref(), signed.as_bytes(), &signature)?;

        // ここから先は、Hub が書いた中身
        let claims: Claims = decode_json(payload)?;
        if !claims.aud.contains(AUDIENCE) {
            return Err(AuthError::Audience);
        }
        if now >= claims.exp.saturating_add(LEEWAY_SECS) {
            return Err(AuthError::Expired);
        }
        if claims
            .nbf
            .is_some_and(|nbf| nbf > now.saturating_add(LEEWAY_SECS))
        {
            return Err(AuthError::NotYetValid);
        }
        if !is_subject(&claims.sub) {
            return Err(AuthError::Subject);
        }
        let field = FieldKey::parse(&claims.field).map_err(|_| AuthError::WrongField)?;
        if field != *key {
            return Err(AuthError::WrongField);
        }
        Ok(VerifiedIdentity {
            role: match claims.role {
                ClaimedRole::Performer => Role::Performer,
                ClaimedRole::Audience => Role::Audience {
                    sub: claims.sub.clone(),
                },
            },
            sub: claims.sub,
            field,
            exp: claims.exp,
            iss: claims.iss,
            field_id: claims.field_id,
            handle: claims.handle,
            persona: claims.persona,
        })
    }

    fn check_signature(
        &self,
        kid: Option<&str>,
        signed: &[u8],
        signature: &[u8],
    ) -> Result<(), AuthError> {
        let keys = self.keys.read().unwrap_or_else(|e| e.into_inner());
        let key = match (kid, keys.as_slice()) {
            (Some(kid), keys) => keys
                .iter()
                .find(|key| key.kid.as_deref() == Some(kid))
                .ok_or(AuthError::UnknownKey)?,
            (None, [only]) => only,
            (None, _) => return Err(AuthError::AmbiguousKey),
        };
        UnparsedPublicKey::new(&ED25519, &key.public)
            .verify(signed, signature)
            .map_err(|_| AuthError::Signature)
    }
}

fn read_keys(json: &str) -> anyhow::Result<Vec<TrustedKey>> {
    let set: JwkSet = serde_json::from_str(json).context("JWK Set（{\"keys\": […]}）ではない")?;
    let keys: Vec<_> = set.keys.into_iter().filter_map(TrustedKey::read).collect();
    anyhow::ensure!(!keys.is_empty(), "使える Ed25519 の公開鍵が 1 つも無い");
    for (i, key) in keys.iter().enumerate() {
        anyhow::ensure!(
            key.kid.is_none() || keys[..i].iter().all(|before| before.kid != key.kid),
            "同じ kid の公開鍵が 2 つある"
        );
    }
    Ok(keys)
}

/// `sub` は要素の名前 `presence.<sub>.<rest>` の一部になる。
/// `.` を許すと、`alice` と `alice.pos` の要素の境目が分からなくなる
fn is_subject(sub: &str) -> bool {
    !sub.is_empty()
        && !sub
            .chars()
            .any(|c| c == '.' || c.is_whitespace() || c.is_control())
}

/// パディング（`=`）付きも、余ったビットが 0 でないものも断る
fn decode(part: &str) -> Result<Vec<u8>, AuthError> {
    URL_SAFE_NO_PAD
        .decode(part)
        .map_err(|_| AuthError::Malformed)
}

fn decode_json<T: DeserializeOwned>(part: &str) -> Result<T, AuthError> {
    serde_json::from_slice(&decode(part)?).map_err(|_| AuthError::Malformed)
}

/// 入口の決まり
#[derive(Clone, Debug)]
pub enum AuthPolicy {
    /// 公開鍵を渡していない、手元の開発用。誰でも演者として入れる
    /// （`join_token` が付いていても、確かめようがないので見ない）
    OpenLocal,
    /// `join_token` が要る
    Jwks(Arc<JwksStore>),
}

impl AuthPolicy {
    /// `key` の field に入ってよいかを、いまの時刻で確かめ、役を決める
    pub fn admit(&self, key: &FieldKey, join_token: Option<&str>) -> Result<Role, AuthError> {
        match self {
            AuthPolicy::OpenLocal => Ok(Role::Performer),
            AuthPolicy::Jwks(store) => {
                let token = join_token.ok_or(AuthError::Missing)?;
                store
                    .verify(token, key, unix_now())
                    .map(|identity| identity.role)
            }
        }
    }
}

/// 時計が UNIX epoch より前なら、どのトークンも期限切れに見える値にする（入れない側に倒す）
fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(i64::MAX, |now| now.as_secs() as i64)
}

#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod issuer;

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::issuer::{Issuer, claims, now, with};
    use super::*;

    const HQ: &str = "@mako~hq";

    fn hq() -> FieldKey {
        FieldKey::parse(HQ).unwrap()
    }

    fn audience(sub: &str) -> Role {
        Role::Audience { sub: sub.into() }
    }

    fn setup() -> (Issuer, JwksStore) {
        let issuer = Issuer::new("k1");
        let store = JwksStore::from_json(&issuer.jwks()).unwrap();
        (issuer, store)
    }

    /// 正しい中身の 1 項目だけを差し替えて確かめる
    fn verify_with(name: &str, value: Value) -> Result<VerifiedIdentity, AuthError> {
        let (issuer, store) = setup();
        let token = issuer.token(&with(claims(HQ, "performer", "usr_mako"), name, value));
        store.verify(&token, &hq(), now())
    }

    #[test]
    fn performer_sets_any_named_slot() {
        for slot in ["light", "presence", "presence.alice.avatar", "."] {
            assert!(Role::Performer.can_set(slot), "{slot}");
        }
        assert!(!Role::Performer.can_set(""));
    }

    #[test]
    fn audience_sets_only_its_own_presence() {
        let alice = audience("alice");
        for slot in [
            "presence.alice.avatar",
            "presence.alice.pos.x",
            "presence.alice..",
        ] {
            assert!(alice.can_set(slot), "{slot}");
        }
        for slot in [
            "",
            "light",
            "presence",
            "presence.",
            "presence..",
            "presence..x",
            "presence.alice",
            "presence.alice.",
            "presence.bob.avatar",
            "presence.alic.avatar",
            "presence.alice2.avatar",
            "presence.Alice.avatar",
            "Presence.alice.avatar",
            " presence.alice.avatar",
            "x.presence.alice.avatar",
            "presencealice.avatar",
        ] {
            assert!(!alice.can_set(slot), "{slot:?}");
        }
        // 空の sub はトークンでは作れないが、作っても何も置き換えられない
        assert!(!audience("").can_set("presence..x"));
    }

    #[test]
    fn valid_token_carries_the_identity() {
        let (issuer, store) = setup();
        let token = issuer.admit(HQ, "performer", "usr_mako");
        let identity = store.verify(&token, &hq(), now()).unwrap();
        assert_eq!(identity.role, Role::Performer);
        assert_eq!(identity.sub, "usr_mako");
        assert_eq!(identity.field, hq());
        assert_eq!(identity.iss.as_deref(), Some("https://hub.chronista.club"));
        assert_eq!(identity.field_id.as_deref(), Some("fld_1"));
        assert_eq!(identity.handle.as_deref(), Some("mako"));

        let token = issuer.admit(HQ, "audience", "usr_alice");
        let identity = store.verify(&token, &hq(), now()).unwrap();
        assert_eq!(identity.role, audience("usr_alice"));
    }

    #[test]
    fn guest_token_has_no_handle_but_a_persona() {
        let (issuer, store) = setup();
        let mut guest = claims(HQ, "audience", "gst_bob");
        guest["handle"] = Value::Null;
        guest["persona"] = json!({ "display_name": "Bob", "color": "#00aaff" });
        let identity = store.verify(&issuer.token(&guest), &hq(), now()).unwrap();
        assert_eq!(identity.handle, None);
        assert_eq!(
            identity.persona,
            Some(PersonaSummary {
                display_name: Some("Bob".into()),
                color: Some("#00aaff".into()),
            })
        );
        // 任意の項目は、どれも省ける
        let least = json!({
            "aud": "club-field", "exp": now() + 60, "sub": "gst_bob",
            "field": HQ, "role": "audience",
        });
        let identity = store.verify(&issuer.token(&least), &hq(), now()).unwrap();
        assert_eq!((identity.iss, identity.persona), (None, None));
    }

    #[test]
    fn jwks_skips_other_keys_and_needs_one_ed25519() {
        let issuer = Issuer::new("k1");
        let short = with(issuer.jwk(), "x", json!("AAAA"));
        let encryption = with(issuer.jwk(), "use", json!("enc"));
        let others = vec![
            json!({ "kty": "RSA", "n": "AQAB", "e": "AQAB", "kid": "rsa" }),
            json!({ "kty": "OKP", "crv": "X25519", "x": issuer.jwk()["x"], "kid": "x" }),
            json!({ "kid": "no-kty" }),
            json!("鍵ではない"),
            short,
            encryption,
        ];
        let mut mixed = others.clone();
        mixed.push(issuer.jwk());
        let store = JwksStore::from_json(&json!({ "keys": mixed }).to_string()).unwrap();
        let token = issuer.admit(HQ, "performer", "usr_mako");
        assert!(store.verify(&token, &hq(), now()).is_ok());

        for bad in [
            json!({ "keys": others }).to_string(),
            json!({ "keys": [] }).to_string(),
            json!({ "keys": [issuer.jwk(), Issuer::new("k1").jwk()] }).to_string(),
            "{}".to_string(),
            "JSON ではない".to_string(),
        ] {
            assert!(JwksStore::from_json(&bad).is_err(), "{bad}");
        }
        let missing = JwksStore::from_file("/nonexistent/jwks.json").unwrap_err();
        assert!(missing.to_string().contains("/nonexistent/jwks.json"));
    }

    #[test]
    fn kid_chooses_the_key() {
        let (k1, k2) = (Issuer::new("k1"), Issuer::new("k2"));
        let both = json!({ "keys": [k1.jwk(), k2.jwk()] }).to_string();
        let both = JwksStore::from_json(&both).unwrap();
        for issuer in [&k1, &k2] {
            let token = issuer.admit(HQ, "performer", "usr_mako");
            assert!(both.verify(&token, &hq(), now()).is_ok());
        }
        let good = claims(HQ, "performer", "usr_mako");
        let signed = |kid: Value| k1.sign(&with(json!({ "alg": "EdDSA" }), "kid", kid), &good);
        let check = |store: &JwksStore, kid| store.verify(&signed(kid), &hq(), now()).err();
        // k1 で署名したのに k2 を名乗る・知らない kid
        assert_eq!(check(&both, json!("k2")), Some(AuthError::Signature));
        assert_eq!(check(&both, json!("k3")), Some(AuthError::UnknownKey));
        // kid が無ければ、鍵が 1 つのときだけ
        assert_eq!(check(&both, Value::Null), Some(AuthError::AmbiguousKey));
        let single = JwksStore::from_json(&k1.jwks()).unwrap();
        assert_eq!(check(&single, Value::Null), None);
        assert_eq!(check(&single, json!("k2")), Some(AuthError::UnknownKey));
    }

    #[test]
    fn only_eddsa_is_accepted() {
        let (issuer, store) = setup();
        let good = claims(HQ, "performer", "usr_mako");
        for alg in ["none", "HS256", "RS256", "eddsa", ""] {
            let token = issuer.sign(&json!({ "alg": alg, "kid": "k1" }), &good);
            assert_eq!(
                store.verify(&token, &hq(), now()),
                Err(AuthError::Algorithm),
                "{alg}"
            );
        }
        let token = issuer.sign(&json!({ "kid": "k1" }), &good);
        assert_eq!(
            store.verify(&token, &hq(), now()),
            Err(AuthError::Malformed)
        );
        let token = issuer.sign(
            &json!({ "alg": "EdDSA", "kid": "k1", "crit": ["b64"], "b64": false }),
            &good,
        );
        assert_eq!(
            store.verify(&token, &hq(), now()),
            Err(AuthError::CriticalExtension)
        );
    }

    #[test]
    fn tampered_tokens_are_refused() {
        let (issuer, store) = setup();
        let check = |token: &str| store.verify(token, &hq(), now()).err();
        let token = issuer.admit(HQ, "audience", "usr_alice");
        let [header, payload, signature] = token.split('.').collect::<Vec<_>>()[..] else {
            unreachable!()
        };
        // 観客のトークンの署名のまま、演者に書き換える
        let forged = URL_SAFE_NO_PAD.encode(claims(HQ, "performer", "usr_alice").to_string());
        assert_eq!(
            check(&format!("{header}.{forged}.{signature}")),
            Some(AuthError::Signature)
        );
        // 同じ kid を名乗る別の鍵
        let imposter = Issuer::new("k1").admit(HQ, "performer", "usr_mako");
        assert_eq!(check(&imposter), Some(AuthError::Signature));
        // 署名が空・短い
        assert_eq!(
            check(&format!("{header}.{payload}.")),
            Some(AuthError::Signature)
        );
        assert_eq!(
            check(&format!("{header}.{payload}.AAAA")),
            Some(AuthError::Signature)
        );
        // 形が崩れている（パディング付きも断る）
        for broken in [
            String::new(),
            "abc".into(),
            format!("{header}.{payload}"),
            format!("{token}.x"),
            format!("{token}=="),
            format!(" {token}"),
        ] {
            assert_eq!(check(&broken), Some(AuthError::Malformed), "{broken:?}");
        }
    }

    #[test]
    fn exp_and_nbf_allow_thirty_seconds_of_skew() {
        let (issuer, store) = setup();
        let mut times = claims(HQ, "performer", "usr_mako");
        times["nbf"] = json!(1_000);
        times["exp"] = json!(2_000);
        let token = issuer.token(&times);
        let at = |now| store.verify(&token, &hq(), now).err();
        assert_eq!(at(969), Some(AuthError::NotYetValid));
        assert_eq!(at(970), None);
        assert_eq!(at(2_029), None);
        assert_eq!(at(2_030), Some(AuthError::Expired));
        // 大きすぎる値で桁あふれしない
        times["exp"] = json!(i64::MAX);
        times["nbf"] = json!(i64::MIN);
        assert!(store.verify(&issuer.token(&times), &hq(), 1_500).is_ok());
        // exp は必須で、数でなければならない
        for exp in [Value::Null, json!("2000")] {
            assert_eq!(verify_with("exp", exp).err(), Some(AuthError::Malformed));
        }
    }

    #[test]
    fn aud_is_club_field_as_text_or_list() {
        for good in [json!("club-field"), json!(["other", "club-field"])] {
            assert!(verify_with("aud", good).is_ok());
        }
        for bad in [json!("other"), json!(["other"]), json!([])] {
            assert_eq!(verify_with("aud", bad).err(), Some(AuthError::Audience));
        }
        let missing = verify_with("aud", Value::Null);
        assert_eq!(missing.err(), Some(AuthError::Malformed));
    }

    #[test]
    fn token_opens_only_its_own_field() {
        let (issuer, store) = setup();
        let token = issuer.admit(HQ, "performer", "usr_mako");
        for other in ["@mako~live", "~hq", "@waki~hq"] {
            let other = FieldKey::parse(other).unwrap();
            assert_eq!(
                store.verify(&token, &other, now()).err(),
                Some(AuthError::WrongField),
                "{other}"
            );
        }
        for bad in ["hq", "@mako#hq", ""] {
            assert_eq!(
                verify_with("field", json!(bad)).err(),
                Some(AuthError::WrongField)
            );
        }
        let missing = verify_with("field", Value::Null);
        assert_eq!(missing.err(), Some(AuthError::Malformed));
    }

    #[test]
    fn sub_must_fit_in_a_slot_name() {
        for bad in ["", "alice.pos", ".", "a b", "a\u{3000}b", "a\nb", "a\0"] {
            assert_eq!(
                verify_with("sub", json!(bad)).err(),
                Some(AuthError::Subject),
                "{bad:?}"
            );
        }
        assert!(verify_with("sub", json!("auth0|alice-1_2")).is_ok());
        let missing = verify_with("sub", Value::Null);
        assert_eq!(missing.err(), Some(AuthError::Malformed));
    }

    #[test]
    fn role_is_performer_or_audience() {
        for bad in [json!("admin"), json!("Performer"), json!(""), Value::Null] {
            assert_eq!(
                verify_with("role", bad.clone()).err(),
                Some(AuthError::Malformed),
                "{bad}"
            );
        }
    }

    #[test]
    fn keys_rotate_and_a_bad_set_keeps_the_old_ones() {
        let (old, store) = setup();
        let new = Issuer::new("k2");
        let ok = |issuer: &Issuer| {
            let token = issuer.admit(HQ, "performer", "usr_mako");
            store.verify(&token, &hq(), now()).is_ok()
        };
        assert!(store.replace_from_json("{\"keys\":[]}").is_err());
        assert!(ok(&old) && !ok(&new));
        store.replace_from_json(&new.jwks()).unwrap();
        assert!(!ok(&old) && ok(&new));
    }

    #[test]
    fn policy_decides_who_needs_a_token() {
        let (issuer, store) = setup();
        assert_eq!(
            AuthPolicy::OpenLocal.admit(&hq(), None),
            Ok(Role::Performer)
        );
        let policy = AuthPolicy::Jwks(Arc::new(store));
        assert_eq!(policy.admit(&hq(), None), Err(AuthError::Missing));
        assert_eq!(policy.admit(&hq(), Some("")), Err(AuthError::Malformed));
        let token = issuer.admit(HQ, "audience", "usr_alice");
        assert_eq!(policy.admit(&hq(), Some(&token)), Ok(audience("usr_alice")));
    }
}
