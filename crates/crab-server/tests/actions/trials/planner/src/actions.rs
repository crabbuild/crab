use std::collections::BTreeMap;
#[path = "../../../../../src/actions/plan/mod.rs"]
pub(crate) mod plan;
use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct Workflow {
    pub(crate) path: String,
    pub(crate) oid: String,
    pub(crate) diagnostic: Option<&'static str>,
    #[serde(skip)]
    pub(crate) source: Option<String>,
}

#[derive(Default, Serialize)]
pub(crate) struct Discovery {
    pub(crate) workflows: Vec<Workflow>,
    diagnostic: Option<&'static str>,
    #[serde(skip)]
    pub(crate) actions: BTreeMap<String, String>,
    #[serde(skip)]
    pub(crate) imports: BTreeMap<String, Result<plan::Import, &'static str>>,
}

impl Discovery {
    fn source(&self, path: &str) -> Option<&String> {
        let workflow = self.workflows.iter().find(|w| w.path == path);
        workflow.map_or_else(|| self.actions.get(path), |w| w.source.as_ref())
    }
}
