use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) struct Browser(String);

impl Browser {
    pub(crate) fn new(name: &str) -> Self {
        Self(format!("crab-test-{name}-{}", Uuid::now_v7().simple()))
    }

    pub(crate) async fn sign_in(&self) {
        self.run(&["wait", "--text", "Continue to sign in"]).await;
        self.run(&[
            "find",
            "role",
            "link",
            "click",
            "--name",
            "Continue to sign in",
            "--exact",
        ])
        .await;
    }

    pub(crate) async fn menu_item(&self, trigger: &str, item: &str) {
        let label = serde_json::to_string(trigger).unwrap();
        self.run(&["wait", &format!("button[aria-label={label}]")])
            .await;
        self.run(&[
            "find", "role", "button", "click", "--name", trigger, "--exact",
        ])
        .await;
        self.run(&["wait", "[role=menu]"]).await;
        self.run(&[
            "find", "role", "menuitem", "click", "--name", item, "--exact",
        ])
        .await;
    }

    /// Replace the text of a controlled editor as a person does. `fill` empties the
    /// field without telling React, which then puts the old text back.
    pub(crate) async fn replace_text(&self, field: &str, text: &str) {
        let field = serde_json::to_string(field).unwrap();
        let select =
            format!("(e => {{ e.focus(); e.select(); }})(document.querySelector({field}))");
        self.run(&["eval", &select]).await;
        self.run(&["keyboard", "type", text]).await;
    }

    pub(crate) async fn choose_select(&self, trigger: &str, value: &str) {
        let value = serde_json::to_string(value).unwrap();
        let option = format!("[role=option][data-value={value}]");
        self.run(&["wait", trigger]).await;
        self.run(&["click", trigger]).await;
        self.run(&["wait", &option]).await;
        self.run(&["click", &option]).await;
    }

    pub(crate) async fn choose_audit_action(&self, value: &str) {
        let value = serde_json::to_string(value).unwrap();
        let option = format!("[role=option][data-value={value}]");
        self.run(&["wait", "#audit-action"]).await;
        self.run(&["click", "#audit-action"]).await;
        self.run(&["wait", &option]).await;
        // Keyboard selection reaches options below the visible menu viewport.
        self.run(&["focus", &option]).await;
        self.run(&["press", "Enter"]).await;
        let submitted = format!("document.querySelector('select[name=action]')?.value === {value}");
        self.run(&["wait", "--fn", &submitted]).await;
    }

    pub(crate) async fn run(&self, arguments: &[&str]) -> String {
        let output = tokio::time::timeout(
            Duration::from_secs(45),
            tokio::process::Command::new("agent-browser")
                .args(["--session", &self.0])
                .args(arguments)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        if !output.status.success() {
            let snapshot = tokio::process::Command::new("agent-browser")
                .args(["--session", &self.0, "snapshot"])
                .output()
                .await
                .unwrap();
            panic!(
                "{:?}: {}\n{}",
                arguments,
                String::from_utf8_lossy(&output.stderr),
                String::from_utf8_lossy(&snapshot.stdout)
            );
        }
        String::from_utf8(output.stdout).unwrap()
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        // Failed qualification must close only its own browser, before fixture
        // storage disappears. Bound cleanup even if its daemon stopped replying.
        let Ok(mut child) = std::process::Command::new("agent-browser")
            .args(["--session", &self.0, "close"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            if child.try_wait().is_ok_and(|value| value.is_some()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}
