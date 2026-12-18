//! The container owner enforces the committed lease even if the guest stops responding.
use super::{Error, Result, sandbox::CLASS, unix_now_ms};
use base64::{Engine, engine::general_purpose::STANDARD};
use cellar::sdk::{Context, HandlerFuture, containers::SandboxExecutor};
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::{sync::Mutex, time::Instant};

struct Timer {
    id: String,
    until: i64,
    deadline: Instant,
}

pub(super) struct Watchdog {
    inner: Arc<dyn SandboxExecutor>,
    docker: reqwest::Client,
    key: VerifyingKey,
    image: String,
    timers: Mutex<BTreeMap<String, Timer>>,
}

impl Watchdog {
    pub(super) async fn install(
        digest: String,
        key: VerifyingKey,
        image: &str,
        fence: &str,
        platform: &str,
    ) -> Result<Arc<Self>> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3));
        #[cfg(unix)]
        let client = client.unix_socket("/var/run/docker.sock");
        if !cfg!(target_os = "linux") {
            return Err(Error::Invalid(
                "Actions require a local Linux container engine",
            ));
        }
        let docker = client.build().map_err(Error::sdk)?;
        for id in [image, fence] {
            let info = inspect(docker.get(format!("http://localhost/images/{id}/json"))).await?;
            if info["Id"] != id || info["Os"] != "linux" || info["Architecture"] != platform {
                return Err(Error::Invalid(
                    "Actions image identity or platform mismatch",
                ));
            }
        }
        let inner =
            cellar_container::ChildExecutor::native_with_executions(digest).map_err(Error::sdk)?;
        Ok(Arc::new(Self {
            inner: Arc::new(inner),
            docker,
            key,
            image: image.to_owned(),
            timers: Default::default(),
        }))
    }

    async fn arm(self: &Arc<Self>, scope: &str, ticket: &[u8]) -> Result<()> {
        let (until, signature): (i64, Vec<u8>) = serde_json::from_slice(ticket)?;
        let message = format!("crab/actions/lease/v1/{scope}/{until}");
        let signature = Signature::from_slice(&signature).map_err(Error::sdk)?;
        self.key
            .verify_strict(message.as_bytes(), &signature)
            .map_err(Error::sdk)?;
        let now = Instant::now();
        let remaining = until.saturating_sub(unix_now_ms()?);
        if !(1..=60_000).contains(&remaining) {
            return Err(Error::Expired);
        }
        let deadline = now + Duration::from_millis(remaining as u64);
        let filters =
            json!({"label":[format!("cellar.cell={scope}"),format!("cellar.class={CLASS}")]});
        let request = self
            .docker
            .get("http://localhost/containers/json")
            .query(&[("filters", filters.to_string())]);
        let rows = inspect(request).await?;
        let id = target(&rows, scope, &self.image)?;
        let mut timers = self.timers.lock().await;
        if Instant::now() >= deadline {
            return Err(Error::Expired);
        }
        if let Some(timer) = timers.get_mut(scope) {
            if timer.id != id
                || timer.until <= unix_now_ms()?
                || timer.deadline <= Instant::now()
                || until < timer.until
            {
                return Err(Error::RequestConflict);
            }
            // A duplicate ticket cannot reset elapsed time after a clock change.
            if until > timer.until {
                timer.deadline = deadline
                    .min(timer.deadline + Duration::from_millis((until - timer.until) as u64));
                timer.until = until;
            }
            return Ok(());
        }
        timers.insert(
            scope.to_owned(),
            Timer {
                id,
                until,
                deadline,
            },
        );
        let owner = self.clone();
        let scope = scope.to_owned();
        // No invocation-local handles survive. The timer only signals the
        // same container and successful catalog destruction disarms it.
        tokio::spawn(async move { owner.enforce(scope, deadline).await });
        Ok(())
    }

    async fn enforce(self: Arc<Self>, scope: String, mut deadline: Instant) {
        loop {
            tokio::time::sleep_until(deadline).await;
            let id = {
                let timers = self.timers.lock().await;
                let Some(timer) = timers.get(&scope) else {
                    return;
                };
                if timer.deadline > Instant::now() {
                    deadline = timer.deadline;
                    continue;
                }
                timer.id.clone()
            };
            // Signal the immutable provider ID only. The catalog still owns
            // deletion and the Repository still charges the generation.
            let response = self
                .docker
                .post(format!("http://localhost/containers/{id}/kill?signal=9"))
                .send()
                .await;
            if matches!(response,Ok(ref r) if matches!(r.status().as_u16(),204|404|409)) {
                self.timers.lock().await.remove(&scope);
                return;
            }
            tracing::warn!(%scope,"Actions host stop pending");
            deadline = Instant::now() + Duration::from_secs(3);
        }
    }
}

async fn inspect(request: reqwest::RequestBuilder) -> Result<Value> {
    let response = request
        .send()
        .await
        .map_err(Error::sdk)?
        .error_for_status()
        .map_err(Error::sdk)?;
    let mut response = response;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(Error::sdk)? {
        if bytes.len() + chunk.len() > 1024 * 1024 {
            return Err(Error::Invalid("Oversized Actions host response"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn target(rows: &Value, scope: &str, image: &str) -> Result<String> {
    let Some([row]) = rows.as_array().map(Vec::as_slice) else {
        return Err(Error::RequestConflict);
    };
    if row["Labels"]["cellar.cell"] != scope
        || row["Labels"]["cellar.class"] != CLASS
        || row["ImageID"] != image
        || row["State"] != "running"
    {
        return Err(Error::RequestConflict);
    }
    let id = row["Id"].as_str().ok_or(Error::RequestConflict)?;
    blake3::Hash::from_hex(id).map_err(Error::sdk)?;
    Ok(id.to_owned())
}

impl SandboxExecutor for Watchdog {
    fn configuration_digest(&self) -> &str {
        self.inner.configuration_digest()
    }

    fn requires_native_capacity(&self) -> bool {
        true
    }

    fn managed_executions(&self) -> bool {
        true
    }

    fn execute(
        self: Arc<Self>,
        context: Context,
        operation: String,
        input: Value,
    ) -> HandlerFuture<Value> {
        Box::pin(async move {
            // The parent routes through Cellar so this runs on the child host.
            // Only the fixed lease writer carries an executor-signed deadline.
            let cmd = &input["options"]["cmd"];
            let arm = operation == "container.exec_output" && cmd[5] == "/tmp/job/lease";
            if arm {
                let scope = &context.identity().ok_or(Error::RequestConflict)?.scope;
                let ticket = STANDARD.decode(cmd[6].as_str().ok_or(Error::RequestConflict)?)?;
                self.arm(scope, &ticket).await?;
            }
            let destroy = operation == "container.destroy";
            let mut result = self
                .inner
                .clone()
                .execute(context.clone(), operation, input)
                .await?;
            if arm {
                result["armed"] = json!(true);
            }
            if destroy && let Some(identity) = context.identity() {
                self.timers.lock().await.remove(&identity.scope);
            }
            Ok(result)
        })
    }
}

#[cfg(test)]
#[path = "watchdog_tests.rs"]
mod tests;
