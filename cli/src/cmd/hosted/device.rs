//! Challenge approval for the selected Crab Server origin.
use super::{Error, Result, client::http_client};
use reqwest::StatusCode;
use serde::Deserialize;
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout_at};

const CLIENT: &str = "crab-cli";
const GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const SCOPE: &str = "repo read:org";
const UNSUPPORTED: &str = "Browser login unavailable. Use crab auth login --hostname HOST --with-token with a personal access token from Settings.";
const EXPIRED: &str = "Browser approval expired. Start login again.";

#[derive(Deserialize)]
struct Challenge {
    verification_uri: String,
    user_code: String,
    device_code: String,
    expires_in: u64,
    interval: u64,
}

impl Challenge {
    fn validate(&self, origin: &str) -> Result<()> {
        // Never launch an arbitrary URL or render server-provided control
        // characters. Only the short code belongs on the terminal.
        if self.verification_uri != format!("{origin}/-/login/device")
            || self.user_code.len() != 11
            || !self.user_code.bytes().enumerate().all(|(i, b)| {
                if i == 5 {
                    b == b'-'
                } else {
                    b.is_ascii_uppercase() || b.is_ascii_digit()
                }
            })
            || self.device_code.len() != 64
            || !self.device_code.bytes().all(|b| b.is_ascii_hexdigit())
            || !(1..=600).contains(&self.expires_in)
            || !(5..=self.expires_in).contains(&self.interval)
        {
            return Err(Error::Invalid("Invalid Crab Server browser login response"));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Grant {
    access_token: String,
    token_type: String,
    expires_in: u64,
    scope: String,
}

#[derive(Deserialize)]
struct Failure {
    error: String,
}

async fn body(mut response: reqwest::Response) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > 16384 {
            return Err(Error::Invalid("Device response exceeds 16 KiB"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(super) async fn login(host: &str, headless: bool) -> Result<String> {
    let origin = format!("https://{host}");
    let client = http_client()?;
    let started = Instant::now();
    let response = client
        .post(format!("{origin}/login/device/code"))
        .form(&[("client_id", CLIENT), ("scope", SCOPE)])
        .send()
        .await?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::NOT_FOUND
        | StatusCode::METHOD_NOT_ALLOWED
        | StatusCode::FORBIDDEN
        | StatusCode::SERVICE_UNAVAILABLE => {
            return Err(Error::Access(UNSUPPORTED));
        }
        status => {
            return Err(Error::Rejected(
                status.as_u16(),
                "Could not start browser login.",
            ));
        }
    }
    let device: Challenge = serde_json::from_slice(&body(response).await?)?;
    device.validate(&origin)?;
    eprintln!(
        "Open {} and enter code {}",
        device.verification_uri, device.user_code
    );
    if !headless {
        crate::auth::oidc::open_browser(&device.verification_uri);
    }
    let deadline = started + Duration::from_secs(device.expires_in);
    let poll = async {
        let mut interval = device.interval;
        let endpoint = format!("{origin}/login/oauth/access_token");
        loop {
            sleep(Duration::from_secs(interval)).await;
            let request = client.post(&endpoint).form(&[
                ("grant_type", GRANT),
                ("client_id", CLIENT),
                ("device_code", device.device_code.as_str()),
            ]);
            let response = match request.send().await {
                Err(error) if error.is_connect() && error.is_timeout() => {
                    interval = (interval * 2).min(device.expires_in);
                    continue;
                }
                result => result?,
            };
            let status = response.status();
            let bytes = body(response).await?;
            match status {
                StatusCode::OK => {
                    let token: Grant = serde_json::from_slice(&bytes)?;
                    if !token.token_type.eq_ignore_ascii_case("Bearer")
                        || !(1..=86400).contains(&token.expires_in)
                        || token.scope != SCOPE
                        || token.access_token.is_empty()
                        || !token.access_token.bytes().all(|b| b.is_ascii_graphic())
                    {
                        return Err(Error::Invalid("Invalid browser login credential"));
                    }
                    return Ok(token.access_token);
                }
                StatusCode::BAD_REQUEST => {
                    let failure: Failure = serde_json::from_slice(&bytes)?;
                    match failure.error.as_str() {
                        "authorization_pending" => {}
                        "slow_down" => interval += 5,
                        "access_denied" => {
                            return Err(Error::Access(
                                "Browser approval denied or sign-in revoked.",
                            ));
                        }
                        "expired_token" => return Err(Error::Access(EXPIRED)),
                        _ => {
                            return Err(Error::Access(
                                "Browser login ended. Check personal access tokens in Settings before restarting.",
                            ));
                        }
                    }
                }
                _ => {
                    return Err(Error::Rejected(
                        status.as_u16(),
                        "Browser login failed. Inspect tokens in Settings before restarting.",
                    ));
                }
            }
        }
    };
    timeout_at(deadline, poll)
        .await
        .map_err(|_| Error::Access(EXPIRED))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_login_rejects_other_origins_and_unsafe_prompts() {
        let origin = "https://git.test:8443";
        let mut challenge = Challenge {
            verification_uri: format!("{origin}/-/login/device"),
            user_code: "ABCDE-23456".into(),
            device_code: "a".repeat(64),
            expires_in: 600,
            interval: 5,
        };
        assert!(challenge.validate(origin).is_ok());
        assert!(challenge.validate("https://git.test").is_err());
        challenge.user_code = "ABCD\n-23456".into();
        assert!(challenge.validate(origin).is_err());
    }
}
