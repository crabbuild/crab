use crate::auth::{AuthError, Key, key};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use openidconnect::CsrfToken;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Opaque locator plus an independently renewable authorization-request challenge.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct OAuthState {
    token: String,
    locator: String,
}
impl std::fmt::Debug for OAuthState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OAuthState(<opaque>)")
    }
}
impl OAuthState {
    pub(in crate::auth) fn new() -> Self {
        Self::with_locator_text(CsrfToken::new_random_len(32).secret())
    }
    pub(in crate::auth) fn for_locator(locator: Key) -> Self {
        Self::with_locator_text(&URL_SAFE_NO_PAD.encode(locator))
    }
    fn with_locator_text(locator: &str) -> Self {
        let challenge = CsrfToken::new_random_len(32);
        Self {
            token: format!("v1.{locator}.{}", challenge.secret()),
            locator: locator.into(),
        }
    }
    pub(in crate::auth) fn parse(value: &str) -> Result<Self, AuthError> {
        let body = value.strip_prefix("v1.").ok_or(AuthError::Invalid)?;
        let (locator, challenge) = body.split_once('.').ok_or(AuthError::Invalid)?;
        for part in [locator, challenge] {
            if part.len() != 43 {
                return Err(AuthError::Invalid);
            }
            let bytes = URL_SAFE_NO_PAD
                .decode(part)
                .map_err(|_| AuthError::Invalid)?;
            if bytes.len() != 32 || URL_SAFE_NO_PAD.encode(&bytes) != part {
                return Err(AuthError::Invalid);
            }
        }
        Ok(Self {
            token: value.into(),
            locator: locator.into(),
        })
    }
    pub(in crate::auth) fn renew(&self) -> Self {
        Self::with_locator_text(&self.locator)
    }
    pub(in crate::auth) fn key(&self) -> Key {
        key(&self.locator)
    }
    pub(in crate::auth) fn secret(&self) -> &str {
        &self.token
    }
    pub(in crate::auth) fn csrf_token(&self) -> CsrfToken {
        CsrfToken::new(self.token.clone())
    }
}
impl Serialize for OAuthState {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.token)
    }
}
impl<'de> Deserialize<'de> for OAuthState {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn each_authorization_request_renews_its_challenge_without_moving_its_record() {
        let first = OAuthState::new();
        let second = first.renew();
        assert_ne!(first, second);
        assert_eq!(first.key(), second.key());
        assert_eq!(OAuthState::parse(first.secret()).unwrap(), first);
        assert_eq!(
            serde_json::from_str::<OAuthState>(&serde_json::to_string(&second).unwrap()).unwrap(),
            second
        );
    }
    #[test]
    fn raw_padded_or_noncanonical_states_are_refused() {
        for value in [
            "",
            "old-opaque-state",
            "v1.bad.bad",
            &format!("v1.{}.{}=", "A".repeat(43), "A".repeat(43)),
            &format!("v1.{}.{}", "A".repeat(43), "B".repeat(43)),
        ] {
            assert!(OAuthState::parse(value).is_err());
        }
    }
}
