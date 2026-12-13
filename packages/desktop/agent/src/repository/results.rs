use super::{BrowseSession, ReadScope};
use crate::{AgentError, Result};
use crab_workflow::results::{LocalResults, ResultsRead, ResultsReader, ResultsResponse};

impl BrowseSession {
    pub(crate) async fn results_read(
        &self,
        request: ResultsRead,
        scope: ReadScope,
    ) -> Result<ResultsResponse> {
        scope.check()?;
        if let Some(root) = &self.work_dir {
            let root = root.clone();
            let result = tokio::task::spawn_blocking(move || {
                let reader = ResultsReader::Local(LocalResults::new(&root)?);
                tokio::runtime::Handle::current().block_on(reader.read(request))
            })
            .await
            .map_err(|source| AgentError::Io(std::io::Error::other(source)))??;
            scope.check()?;
            return Ok(result);
        }
        let remote = self
            .remote
            .as_ref()
            .ok_or_else(|| AgentError::Other("Results repository session is unavailable".into()))?;
        Ok(remote
            .repository
            .remote()?
            .results()
            .read(request)
            .with_options(scope.options())
            .await?)
    }
}

#[cfg(test)]
#[path = "results_tests.rs"]
mod tests;
