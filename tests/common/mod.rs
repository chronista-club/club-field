//! テスト用の `join_token` の発行役（Hub の代わり）。
//! 結合テストと、`src/auth.rs` の単体テスト（`#[path]`）が使う。
#![allow(dead_code)] // テストのファイルごとに、使うものが違う

use std::time::{SystemTime, UNIX_EPOCH};

use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// Ed25519 の鍵 1 つと、その `kid`
pub struct Issuer {
    pub kid: String,
    pair: Ed25519KeyPair,
}

impl Issuer {
    pub fn new(kid: &str) -> Self {
        Self {
            kid: kid.into(),
            pair: Ed25519KeyPair::generate().unwrap(),
        }
    }

    /// 公開鍵の JWK（RFC 8037）
    pub fn jwk(&self) -> Value {
        json!({
            "kty": "OKP",
            "crv": "Ed25519",
            "x": URL_SAFE_NO_PAD.encode(self.pair.public_key().as_ref()),
            "kid": self.kid,
            "use": "sig",
            "alg": "EdDSA",
        })
    }

    /// この鍵だけの JWK Set
    pub fn jwks(&self) -> String {
        json!({ "keys": [self.jwk()] }).to_string()
    }

    /// ヘッダも中身も好きに書いて署名する
    pub fn sign(&self, header: &Value, claims: &Value) -> String {
        let signed = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature = self.pair.sign(signed.as_bytes());
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
    }

    /// 正しいヘッダで署名する
    pub fn token(&self, claims: &Value) -> String {
        self.sign(
            &json!({ "alg": "EdDSA", "typ": "JWT", "kid": self.kid }),
            claims,
        )
    }

    /// `field` に `role` で入れる、いま有効なトークン
    pub fn admit(&self, field: &str, role: &str, sub: &str) -> String {
        self.token(&claims(field, role, sub))
    }
}

/// Hub が発行するのと同じ形の中身（5 分有効）
pub fn claims(field: &str, role: &str, sub: &str) -> Value {
    json!({
        "iss": "https://hub.chronista.club",
        "aud": "club-field",
        "sub": sub,
        "exp": now() + 300,
        "field": field,
        "field_id": "fld_1",
        "role": role,
        "handle": "mako",
        "persona": { "display_name": "Mako", "color": "#ff8800" },
    })
}

/// 中身の 1 項目を差し替える（`Value::Null` なら項目ごと消す）
pub fn with(mut claims: Value, name: &str, value: Value) -> Value {
    let map = claims.as_object_mut().unwrap();
    if value.is_null() {
        map.remove(name);
    } else {
        map.insert(name.into(), value);
    }
    claims
}
