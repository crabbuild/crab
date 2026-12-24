//! Compiles the planner in `src/actions/plan/` with stand-ins for the few types
//! that it takes from the rest of the server.
#![allow(dead_code, unused_imports)]
pub(crate) mod actions;

pub(crate) mod config {
    pub(crate) fn valid_repository_component(value: &str) -> bool {
        !value.is_empty()
            && value.len() <= 100
            && !matches!(value, "." | "..")
            && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    }
}

pub(crate) mod cells {
    pub(crate) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

    pub(crate) mod actions {
        use serde::{Deserialize, Serialize};
        use uuid::Uuid;

        #[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
        pub(crate) struct Key { pub repository: Uuid, pub run: Uuid, pub attempt: u32 }

        impl Key {
            pub(crate) fn run_id(self) -> String { self.run.as_u128().to_string() }
        }

        #[derive(Clone, Debug, Deserialize)]
        pub(crate) struct Run {
            pub key: Key,
            pub push: Option<super::repository::actions::push::Origin>,
            pub pull: Option<super::repository::actions::pull::Origin>,
            #[serde(default)]
            pub schedule: Option<String>,
            #[serde(default)]
            pub reference: String,
            pub full_name: String,
            pub commit: String,
        }
    }

    pub(crate) mod repository {
        pub(crate) mod actions {
            pub(crate) mod queue {
                use serde::Deserialize;

                #[derive(Clone, Debug, Deserialize)]
                pub(crate) struct Publication { pub prefix: String }

                #[derive(Clone, Debug, Deserialize)]
                pub(crate) struct Target { pub publication: Publication }
            }

            pub(crate) mod push {
                use serde::Deserialize;

                #[derive(Clone, Debug, Deserialize)]
                pub(crate) struct Origin { pub previous: Option<String> }
            }

            pub(crate) mod pull {
                use super::queue;
                use serde::Deserialize;

                #[derive(Clone, Debug, Deserialize)]
                #[serde(rename_all = "snake_case")]
                pub(crate) enum Activity { Opened, Reopened, Synchronize, BaseRefresh, MergeGroup(Box<queue::Target>) }

                impl Activity {
                    pub(crate) fn name(&self) -> &'static str {
                        match self {
                            Self::MergeGroup(_) => "checks_requested",
                            Self::Opened => "opened",
                            Self::Reopened => "reopened",
                            Self::Synchronize | Self::BaseRefresh => "synchronize",
                        }
                    }
                }

                #[derive(Clone, Debug, Deserialize)]
                pub(crate) struct Origin {
                    pub activity: Activity, pub number: u64, pub base_ref: String, pub base_oid: String,
                    pub head_ref: String, pub head_oid: String,
                }

                impl Origin {
                    pub(crate) fn group(&self) -> Option<&queue::Target> {
                        match &self.activity { Activity::MergeGroup(target) => Some(target), _ => None }
                    }

                    pub(crate) fn reference(&self) -> String {
                        if self.group().is_some() { return format!("refs/crab/merge-queue/{}", self.number); }
                        format!("refs/pull/{}/merge", self.number)
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod survey;
