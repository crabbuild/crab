use super::*;
use std::{
    collections::BTreeSet,
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

mod policy;
#[cfg(test)]
mod tests;
use policy::Policy;

pub(super) struct Network {
    policy: Policy,
    allowed: Option<BTreeSet<(String, String)>>,
    witness: Arc<Mutex<blake3::Hasher>>,
    #[cfg(test)]
    answers: Mutex<Option<std::collections::VecDeque<Vec<SocketAddr>>>>,
}

// Discovery and exchange share this client. Its lifetime-bound SDK future must
// remain Send when it crosses the public and private Axum handler boundaries.
impl<'c> AsyncHttpClient<'c> for Network {
    type Error = AuthError;
    type Future =
        Pin<Box<dyn Future<Output = Result<openidconnect::HttpResponse, AuthError>> + Send + 'c>>;

    fn call(&'c self, request: openidconnect::HttpRequest) -> Self::Future {
        Box::pin(self.send(request, 1024 * 1024))
    }
}

impl Network {
    pub(super) fn new(
        allow_http: bool,
        allowed: Option<BTreeSet<(String, String)>>,
        key: &[u8; 32],
    ) -> Self {
        Self::with_policy(Policy::Platform { allow_http }, allowed, key)
    }

    pub(super) fn connection_test(
        owner: Owner,
        public_url: &Url,
        allowed: Option<BTreeSet<(String, String)>>,
        key: &[u8; 32],
    ) -> Result<Self, AuthError> {
        let policy = Policy::connection_test(owner, public_url)?;
        Ok(match policy {
            Policy::Platform { allow_http } => Self::new(allow_http, allowed, key),
            Policy::Tenant { .. } => Self::with_policy(policy, allowed, key),
        })
    }

    fn with_policy(
        policy: Policy,
        allowed: Option<BTreeSet<(String, String)>>,
        key: &[u8; 32],
    ) -> Self {
        let mut witness = blake3::Hasher::new_keyed(key);
        match policy {
            Policy::Platform { .. } => {
                witness.update(b"crab platform provider network v1\0");
            }
            Policy::Tenant { tenant, .. } => {
                witness.update(b"crab tenant connection test network v1\0");
                witness.update(tenant.as_bytes());
            }
        }
        Self {
            policy,
            allowed,
            witness: Arc::new(Mutex::new(witness)),
            #[cfg(test)]
            answers: Mutex::new(None),
        }
    }

    pub(super) async fn validate_endpoint(&self, raw: &str) -> Result<(), AuthError> {
        let url = Url::parse(raw).map_err(AuthError::provider)?;
        crate::config::validate_identity_url(&url, self.policy.allow_http())
            .map_err(AuthError::provider)?;
        if matches!(self.policy, Policy::Tenant { .. }) {
            self.addresses(&url).await?;
        }
        Ok(())
    }

    async fn addresses(&self, url: &Url) -> Result<Vec<SocketAddr>, AuthError> {
        let port = url.port_or_known_default().ok_or(AuthError::Invalid)?;
        #[cfg(test)]
        let controlled = {
            self.answers
                .lock()
                .map_err(|_| AuthError::Invalid)?
                .as_mut()
                .map(|answers| answers.pop_front().ok_or(AuthError::Invalid))
                .transpose()?
        };
        #[cfg(test)]
        if let Some(addresses) = controlled {
            return self.checked_addresses(url, addresses);
        }
        let addresses = match url.host().ok_or(AuthError::Invalid)? {
            url::Host::Ipv4(ip) => vec![SocketAddr::new(ip.into(), port)],
            url::Host::Ipv6(ip) => vec![SocketAddr::new(ip.into(), port)],
            url::Host::Domain(host) => tokio::time::timeout(
                Duration::from_secs(3),
                tokio::net::lookup_host((host, port)),
            )
            .await
            .map_err(AuthError::provider)?
            .map_err(AuthError::provider)?
            .take(33)
            .collect(),
        };
        self.checked_addresses(url, addresses)
    }

    fn checked_addresses(
        &self,
        url: &Url,
        mut addresses: Vec<SocketAddr>,
    ) -> Result<Vec<SocketAddr>, AuthError> {
        addresses.sort_unstable();
        addresses.dedup();
        if addresses.is_empty() || addresses.len() > 32 {
            return Err(AuthError::Invalid);
        }
        self.policy.validate_addresses(url, &addresses)?;
        Ok(addresses)
    }

    pub(super) fn witness(&self) -> Result<[u8; 32], AuthError> {
        Ok(*self
            .witness
            .lock()
            .map_err(|_| AuthError::Invalid)?
            .finalize()
            .as_bytes())
    }

    pub(super) async fn send(
        &self,
        request: openidconnect::HttpRequest,
        limit: usize,
    ) -> Result<openidconnect::HttpResponse, AuthError> {
        let url = Url::parse(&request.uri().to_string()).map_err(AuthError::provider)?;
        crate::config::validate_identity_url(&url, self.policy.allow_http())
            .map_err(AuthError::provider)?;
        if self.allowed.as_ref().is_some_and(|allowed| {
            !allowed.contains(&(request.method().as_str().to_owned(), url.to_string()))
        }) {
            return Err(AuthError::Invalid);
        }
        let host = url.host_str().ok_or(AuthError::Invalid)?;
        // Re-resolve and qualify every send, then pin those exact addresses.
        // Endpoint inspection alone would leave a DNS-rebinding gap before IO.
        let addresses = self.addresses(&url).await?;
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .connect_timeout(Duration::from_secs(3))
            .resolve_to_addrs(host, &addresses)
            .build()
            .map_err(AuthError::provider)?;
        let method = request.method().as_str().to_owned();
        let mut response = http
            .execute(request.try_into().map_err(AuthError::provider)?)
            .await
            .map_err(AuthError::provider)?;
        let mut builder = axum::http::Response::builder()
            .status(response.status())
            .version(response.version());
        for (name, value) in response.headers() {
            builder = builder.header(name, value);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(AuthError::provider)? {
            if body
                .len()
                .checked_add(chunk.len())
                .is_none_or(|len| len > limit)
            {
                return Err(AuthError::Invalid);
            }
            body.extend_from_slice(&chunk);
        }
        let mut witness = self.witness.lock().map_err(|_| AuthError::Invalid)?;
        witness.update(&serde_json::to_vec(&(
            method,
            url.as_str(),
            response.status().as_u16(),
            addresses,
        ))?);
        witness.update(blake3::hash(&body).as_bytes());
        builder.body(body).map_err(AuthError::provider)
    }
}
